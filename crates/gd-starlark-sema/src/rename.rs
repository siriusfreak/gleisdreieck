//! Rename planning (docs/DESIGN.md §4.7.7; HG `rename/*`, `BazelLabelReference.handleElementRename`).

use crate::messages as msg;
use crate::scope::{Analysis, BindKind, ScopeKind};
use crate::util;
use crate::{RenamePlan, TargetRename, World};
use gd_core::{Edit, TextRange};
use gd_label::Resolved;
use gd_starlark_syntax::ast::Expr;
use gd_starlark_syntax::lexer::Kw;
use gd_starlark_syntax::{FileKind, Parse, query};

/// A rule target of this BUILD file named at `offset`: its `name` literal (or a local label string `":x"` / `"x"`
/// naming it). Returns `(name content range, name, range to rename at the caret)`.
fn local_target_at(p: &Parse, a: &Analysis, offset: u32) -> Option<(TextRange, String, TextRange)> {
    if a.file_kind() != FileKind::Build {
        return None;
    }
    let calls = query::top_level_calls(&p.file);
    let names: Vec<&gd_starlark_syntax::ast::StrLit> = calls.iter().filter_map(|c| c.name).collect();
    if let Some(n) = names.iter().find(|n| n.content_range.contains_inclusive(offset)) {
        return Some((n.content_range, n.value.clone(), n.content_range));
    }
    let c = util::string_at(p, offset)?;
    let v = c.lit.value.as_str();
    let name = v.strip_prefix(':').unwrap_or(v);
    if name.is_empty() || name.contains(':') || name.starts_with('/') || name.starts_with('@') {
        return None;
    }
    if c.lit.value.len() as u64 != u64::from(c.lit.content_range.len()) {
        return None;
    }
    let decl = names.iter().find(|n| n.value == name)?;
    let start = c.lit.content_range.end - crate::scope::ix(name.len());
    Some((decl.content_range, name.to_string(), TextRange::new(start, c.lit.content_range.end)))
}

pub(crate) fn prepare_rename(p: &Parse, a: &Analysis, offset: u32) -> Option<(TextRange, String)> {
    if let Some(r) = a.ref_at(offset) {
        let sym = a.symbol_of(r)?;
        let b = a.binding(sym)?;
        if let BindKind::Load { load_ix, sym_ix } = b.kind {
            // Renaming the local name of `load(…, "x")` is fine (it becomes an alias); the string itself names the
            // exported symbol and is not renamed here.
            let sym_info = a.loads.get(load_ix as usize)?.symbols.get(sym_ix as usize)?;
            if !sym_info.named && r.own.is_some() {
                return None;
            }
        }
        return Some((r.range, r.name.clone()));
    }
    let (_, name, at) = local_target_at(p, a, offset)?;
    Some((at, name))
}

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && Kw::from_word(s).is_none()
}

pub(crate) fn rename(
    p: &Parse,
    a: &Analysis,
    w: &dyn World,
    offset: u32,
    new_name: &str,
) -> Result<RenamePlan, String> {
    if let Some(r) = a.ref_at(offset) {
        let sym = a.symbol_of(r).ok_or_else(|| "Cannot rename this element".to_string())?;
        if !is_identifier(new_name) {
            return Err(format!("'{new_name}' is not a valid identifier"));
        }
        let b = a.binding(sym).ok_or_else(|| "Cannot rename this element".to_string())?;
        check_name_conflict(a, sym, new_name, w)?;
        let mut edits = Vec::new();
        for (range, _) in a.occurrences(sym) {
            let text = new_name.to_string();
            if let BindKind::Load { load_ix, sym_ix } = b.kind
                && let Some(s) = a.loads.get(load_ix as usize).and_then(|l| l.symbols.get(sym_ix as usize))
                && !s.named
                && range == s.local_range
            {
                // `load(…, "x")` → `load(…, new = "x")`.
                edits.push(Edit { range: s.name_range, text: format!("{new_name} = \"{}\"", s.name) });
                continue;
            }
            if range.is_empty() {
                continue;
            }
            edits.push(Edit { range, text });
        }
        return Ok(RenamePlan { in_file: edits, target_rename: None });
    }
    let (decl, old, _) = local_target_at(p, a, offset).ok_or_else(|| "Cannot rename this element".to_string())?;
    if !gd_label::validate_target_name(new_name) {
        return Err(format!("'{new_name}' is not a valid target name"));
    }
    if old == new_name {
        return Ok(RenamePlan { in_file: Vec::new(), target_rename: None });
    }
    if query::top_level_calls(&p.file).iter().filter_map(|c| c.name).any(|n| n.value == new_name) {
        return Err(msg::rename_target_conflict(new_name, util::file_name(w.file_path())));
    }
    let mut in_file = vec![Edit { range: decl, text: new_name.to_string() }];
    let target_rename = w.file_label(w.file_path()).and_then(|own| {
        let (pkg, _) = own.rsplit_once(':')?;
        Some(TargetRename {
            canonical_label: format!("{pkg}:{old}"),
            old_name: old.clone(),
            new_name: new_name.to_string(),
        })
    });
    // Label strings of this file that name the target.
    let local = TargetRename { canonical_label: String::new(), old_name: old.clone(), new_name: new_name.to_string() };
    for e in label_edits(p, w, &local, true) {
        if e.range != decl && !in_file.contains(&e) {
            in_file.push(e);
        }
    }
    in_file.sort_by_key(|e| e.range.start);
    Ok(RenamePlan { in_file, target_rename })
}

/// HG `StarlarkRenamePsiElementProcessor.findNamedElementConflicts`: another binding of the new name in the same or
/// an enclosing scope (same namespace).
fn check_name_conflict(a: &Analysis, sym: u32, new_name: &str, w: &dyn World) -> Result<(), String> {
    let Some(b) = a.binding(sym) else { return Ok(()) };
    let mut cur = Some(b.scope);
    // The innermost scope's name for the message: a def's name, else the file name.
    let scope_name = a
        .scope(b.scope)
        .and_then(|s| if s.kind == ScopeKind::Def { s.name.clone() } else { None })
        .unwrap_or_else(|| util::file_name(w.file_path()).to_string());
    while let Some(si) = cur {
        let Some(s) = a.scope(si) else { break };
        if let Some(ids) = s.by_name.get(new_name)
            && ids.iter().any(|&id| a.binding(id).is_some_and(|o| o.is_value() == b.is_value()))
        {
            return Err(msg::rename_name_conflict(new_name, &scope_name));
        }
        cur = s.parent;
    }
    Ok(())
}

pub(crate) fn label_reference_edits(text: &str, p: &Parse, w: &dyn World, rename: &TargetRename) -> Vec<Edit> {
    label_edits(p, w, rename, false).into_iter().filter(|e| text.get(e.range.as_usize()).is_some()).collect()
}

/// Edits of label strings resolving to the renamed target. With `local`, the target is declared in this BUILD file
/// (no canonical comparison).
fn label_edits(p: &Parse, w: &dyn World, rename: &TargetRename, local: bool) -> Vec<Edit> {
    let mut out = Vec::new();
    let mut lits = Vec::new();
    util::for_each_expr(&p.file, &mut |e| {
        if let Expr::Str(s) = e
            && (s.value.contains(rename.old_name.as_str()))
        {
            lits.push(s);
        }
    });
    let names: std::collections::HashSet<TextRange> =
        query::top_level_calls(&p.file).iter().filter_map(|c| c.name).map(|n| n.range).collect();
    for s in lits {
        if names.contains(&s.range) || s.value.len() as u64 != u64::from(s.content_range.len()) {
            continue;
        }
        if s.value.chars().any(char::is_whitespace) {
            continue;
        }
        let Ok(label) = gd_label::parse(&s.value) else { continue };
        if label.target_name() != Some(rename.old_name.as_str()) {
            continue;
        }
        let Resolved::Target { build_file, name } = w.resolve_label(&s.value, false) else { continue };
        if name != rename.old_name {
            continue;
        }
        if local {
            if build_file != w.file_path() {
                continue;
            }
        } else {
            let Some(own) = w.file_label(&build_file) else { continue };
            let Some((pkg, _)) = own.rsplit_once(':') else { continue };
            if format!("{pkg}:{name}") != rename.canonical_label {
                continue;
            }
        }
        if let Some(e) = name_part_edit(&s.value, s.content_range, &rename.old_name, &rename.new_name) {
            out.push(e);
        }
    }
    out
}

/// Replaces the target-name part of a label's content (`//a:old` → `//a:new`, `:old`, `old`, implicit `//a/old` →
/// `//a/old:new`).
fn name_part_edit(value: &str, content: TextRange, old: &str, new: &str) -> Option<Edit> {
    let len = crate::scope::ix(value.len());
    if let Some(colon) = value.rfind(':') {
        let start = content.start + crate::scope::ix(colon + 1);
        return Some(Edit { range: TextRange::new(start, content.start + len), text: new.to_string() });
    }
    if value.starts_with("//") || value.starts_with('@') {
        // Implicit target (`//a/old`): keep the package, add the new name.
        return Some(Edit { range: TextRange::empty(content.start + len), text: format!(":{new}") });
    }
    (value == old).then(|| Edit { range: content, text: new.to_string() })
}
