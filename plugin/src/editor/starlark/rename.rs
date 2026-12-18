//! Rename across files (docs/DESIGN.md §4.7.7).
//!
//! The in-file plan comes from `gd_starlark_sema::rename`. Other files are found with one whole-word text search for
//! the old name over BUILD/`.bzl`/`.bazel` files (≤ [`MAX_HITS`] hits, ≤ [`MAX_FILES`] files), then parsed:
//! - a renamed BUILD target: `gd_starlark_sema::label_reference_edits` per candidate (label strings naming it);
//! - a renamed public top-level `.bzl` symbol: `load()` statements of candidates whose module resolves to this file
//!   and that load the symbol; `load(m, "old")` becomes `load(m, old = "new")` (the loader keeps its local name) and
//!   `load(m, x = "old")` becomes `load(m, x = "new")`.
//!
//! With `cross_files == false` (the host's document index covers the project, API 1.24) only the in-file plan is
//! returned: the host renames the other files from the index anchors and drops plugin edits that overlap its own.

use crate::convert::Text;
use crate::doccache::DocEntry;
use crate::world::{HostFs, SdkWorld};
use gd_core::{Edit, LineIndex, paths};
use gd_label::Resolved;
use gd_starlark_sema::{self as sema, World};
use gd_starlark_syntax::ast::Stmt;
use gd_starlark_syntax::{FileKind, Parse};
use openidea_plugin::{Error, Position, TextEdit};
use std::collections::BTreeMap;

/// Text-search hits considered.
pub const MAX_HITS: u32 = 2_000;
/// Other files parsed.
pub const MAX_FILES: usize = 300;
/// Files searched (host globs, project-relative).
pub const SEARCH_GLOBS: [&str; 4] = ["**/BUILD", "**/BUILD.bazel", "**/*.bzl", "**/*.bazel"];

/// Edits of one file, keyed by absolute path.
type FileEdits = BTreeMap<String, Vec<TextEdit>>;

pub(super) fn rename(
    e: &DocEntry,
    w: &SdkWorld<'_>,
    fs: &dyn HostFs,
    doc_path: &str,
    at: Position,
    new_name: &str,
    cross_files: bool,
) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    let t = Text::new(e.text(), &e.li);
    let offset = t.offset(at);
    let plan = sema::rename(e.parse(), &e.analysis, w, offset, new_name).map_err(Error::Invalid)?;
    let mut out: FileEdits = BTreeMap::new();
    out.insert(doc_path.to_string(), plan.in_file.iter().map(|x| t.edit(x)).collect());
    if !cross_files {
        return Ok(out.into_iter().filter(|(_, v)| !v.is_empty()).collect());
    }
    if let Some(tr) = &plan.target_rename {
        for (path, text, edits) in
            other_files(w, fs, doc_path, &tr.old_name, |text, p, ow| sema::label_reference_edits(text, p, ow, tr))
        {
            push_edits(&mut out, &path, &text, &edits);
        }
    } else if let Some(old) = exported_symbol(e, w, offset) {
        let this = paths::normalize(doc_path);
        for (path, text, edits) in
            other_files(w, fs, doc_path, &old, |_, p, ow| load_edits(p, ow, &this, &old, new_name))
        {
            push_edits(&mut out, &path, &text, &edits);
        }
    }
    Ok(out.into_iter().filter(|(_, v)| !v.is_empty()).collect())
}

fn push_edits(out: &mut FileEdits, path: &str, text: &str, edits: &[Edit]) {
    if edits.is_empty() {
        return;
    }
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    out.entry(path.to_string()).or_default().extend(edits.iter().map(|x| t.edit(x)));
}

/// The name of the public top-level `.bzl` symbol under the caret (a `def`, assignment or declaration that other
/// files can load), else `None`.
fn exported_symbol(e: &DocEntry, w: &SdkWorld<'_>, offset: u32) -> Option<String> {
    if e.kind != FileKind::Extension {
        return None;
    }
    let (_, name) = sema::prepare_rename(e.parse(), &e.analysis, offset)?;
    if name.starts_with('_') {
        return None;
    }
    let occurrences = sema::document_highlights(e.parse(), &e.analysis, offset);
    let suffix = format!("#{name}");
    let edges = sema::index_edges(e.parse(), &e.analysis, w);
    let defined_here =
        edges.definitions.iter().any(|(key, r)| key.ends_with(&suffix) && occurrences.iter().any(|(o, _)| o == r));
    defined_here.then_some(name)
}

/// Candidate files (other than the document) containing `word`, read and parsed, with the edits `f` computes for
/// each: `(path, text, edits)`.
fn other_files(
    w: &SdkWorld<'_>,
    fs: &dyn HostFs,
    doc_path: &str,
    word: &str,
    f: impl Fn(&str, &Parse, &dyn World) -> Vec<Edit>,
) -> Vec<(String, String, Vec<Edit>)> {
    let this = paths::normalize(doc_path);
    let Ok(files) = fs.search_files(word, &SEARCH_GLOBS, MAX_HITS) else { return Vec::new() };
    let mut out = Vec::new();
    for path in files.into_iter().filter(|p| *p != this).take(MAX_FILES) {
        let Some(src) = w.parsed_found(&path) else { continue };
        let (text, parse) = &*src;
        let ow = w.for_other(&path, text);
        let edits = f(text, parse, &ow);
        if !edits.is_empty() {
            out.push((path, text.clone(), edits));
        }
    }
    out
}

/// `load()` edits in another file for a renamed symbol of `target` (absolute path of the renamed file).
fn load_edits(p: &Parse, w: &dyn World, target: &str, old: &str, new: &str) -> Vec<Edit> {
    let mut out = Vec::new();
    for s in &p.file.stmts {
        let Stmt::Load(l) = s else { continue };
        let Some(module) = &l.module else { continue };
        if !l.symbols.iter().any(|sym| sym.name.value == old) {
            continue;
        }
        match w.resolve_label(&module.value, true) {
            Resolved::File(f) if paths::normalize(&f) == target => {}
            _ => continue,
        }
        for sym in l.symbols.iter().filter(|sym| sym.name.value == old) {
            let exact = sym.name.value.len() as u64 == u64::from(sym.name.content_range.len());
            if sym.local.is_some() && exact {
                out.push(Edit { range: sym.name.content_range, text: new.to_string() });
            } else if sym.local.is_none() {
                out.push(Edit { range: sym.name.range, text: format!("{old} = \"{new}\"") });
            }
        }
    }
    out.sort_by_key(|x: &Edit| x.range.start);
    out.dedup_by_key(|x| x.range);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_edits_alias_or_rewrite_the_string() {
        let text = "load(\"//lib:defs.bzl\", \"old\", x = \"old\", \"other\")\nload(\"//x:y.bzl\", \"old\")\n";
        let p = gd_starlark_syntax::parse(text);
        struct W;
        impl World for W {
            fn file_path(&self) -> &str {
                "/ws/BUILD"
            }
            fn builtins(&self) -> &gd_builtins::Builtins {
                crate::world::empty_builtins()
            }
            fn bazel_version(&self) -> Option<&gd_core::BazelVersion> {
                None
            }
            fn resolve_label(&self, label: &str, _only_files: bool) -> Resolved {
                match label {
                    "//lib:defs.bzl" => Resolved::File("/ws/lib/defs.bzl".into()),
                    _ => Resolved::File("/ws/x/y.bzl".into()),
                }
            }
            fn read_parsed(&self, _abs_path: &str) -> Option<std::rc::Rc<(String, Parse)>> {
                None
            }
            fn target_labels(&self, _prefix: &str, _limit: usize) -> Vec<sema::TargetHint> {
                Vec::new()
            }
            fn package_files(&self, _package_dir: &str, _limit: usize) -> Vec<String> {
                Vec::new()
            }
            fn bzl_labels(&self, _prefix: &str, _limit: usize) -> Vec<String> {
                Vec::new()
            }
            fn glob(&self, _package_dir: &str, _spec: &gd_label::glob::GlobSpec) -> Option<Vec<String>> {
                None
            }
            fn label_display(&self, canonical: &str) -> String {
                canonical.to_string()
            }
        }
        let edits = load_edits(&p, &W, "/ws/lib/defs.bzl", "old", "new");
        let mut out = text.to_string();
        for e in edits.iter().rev() {
            out.replace_range(e.range.as_usize(), &e.text);
        }
        assert_eq!(
            out,
            "load(\"//lib:defs.bzl\", old = \"new\", x = \"new\", \"other\")\nload(\"//x:y.bzl\", \"old\")\n"
        );
    }
}
