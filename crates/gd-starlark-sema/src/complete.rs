//! Completion (docs/DESIGN.md §4.7.2; HG `completion/*`, `BazelLabelReference.getVariants`,
//! `StarlarkVisibilityReference`, `StarlarkLoadReference.getVariants`, `StarlarkLocalVariableReference.getVariants`).

use crate::World;
use crate::calls::{self, Callee};
use crate::nav::{self, LoadPart};
use crate::scope::{Analysis, BindKind, ScopeKind};
use crate::util::{self, StrCtx};
use crate::xfile;
use gd_builtins::complete::{ARGUMENT_SORT_PREFIX, argument_candidates, function_candidates};
use gd_core::{CompletionCandidate, CompletionKind, TextRange};
use gd_starlark_syntax::Parse;
use gd_starlark_syntax::ast::{Arg, CallExpr, Expr, ParamKind, Stmt};
use gd_starlark_syntax::lexer::TokenKind;
use gd_starlark_syntax::query::{self, NodeRef};
use std::collections::HashSet;

/// Upper bound of candidates asked from the world per category.
const LIMIT: usize = 500;
/// Named arguments whose string values are package files (HG: `srcs`, `hdrs`, `src`; extended with `data` and
/// friends).
const FILE_ARGS: &[&str] = &["srcs", "hdrs", "src", "data", "textual_hdrs", "resources", "resource_strip_prefix"];

fn candidate(label: &str, kind: CompletionKind) -> CompletionCandidate {
    CompletionCandidate {
        label: label.to_string(),
        insert: label.to_string(),
        snippet: false,
        kind,
        detail: None,
        doc_markdown: None,
        sort: None,
        replace: None,
        filter: None,
    }
}

/// A candidate replacing a string literal's content.
fn string_candidate(
    label: &str,
    kind: CompletionKind,
    content: TextRange,
    sort: Option<String>,
) -> CompletionCandidate {
    CompletionCandidate { replace: Some(content), filter: Some(label.to_string()), sort, ..candidate(label, kind) }
}

pub(crate) fn completions(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<CompletionCandidate> {
    // No completion inside comments and numbers (HG `StarlarkCompletionConfidence`).
    let i = p.tokens.partition_point(|t| t.range.end < offset);
    for t in p.tokens.get(i..).unwrap_or_default().iter().take_while(|t| t.range.start <= offset) {
        let inside = t.range.start < offset && offset <= t.range.end;
        match t.kind {
            TokenKind::Comment if inside => return Vec::new(),
            TokenKind::Int | TokenKind::Float if t.range.contains_inclusive(offset) && t.range.start < offset => {
                return Vec::new();
            }
            _ => {}
        }
    }
    if let Some(part) = nav::load_part_at(a, offset) {
        return load_completions(w, part, offset);
    }
    if let Some(c) = util::string_at(p, offset) {
        if c.lit.content_range.contains_inclusive(offset) {
            return string_completions(p, w, &c, offset);
        }
        return Vec::new();
    }
    ident_completions(p, a, w, offset)
}

// --- load() -------------------------------------------------------------------------------------------------------

fn load_completions(w: &dyn World, part: LoadPart<'_>, offset: u32) -> Vec<CompletionCandidate> {
    match part {
        LoadPart::Module(l) => {
            let Some((value, _, content)) = &l.module else { return Vec::new() };
            if !content.contains_inclusive(offset) {
                return Vec::new();
            }
            let prefix = prefix_of(value, *content, offset);
            bzl_label_candidates(w, &prefix, *content)
        }
        LoadPart::Symbol(l, sym) => {
            if !sym.name_content.contains_inclusive(offset) {
                return Vec::new();
            }
            let Some((module, _, _)) = &l.module else { return Vec::new() };
            let loaded: HashSet<&str> =
                l.symbols.iter().filter(|s| s.name != sym.name).map(|s| s.name.as_str()).collect();
            loaded_file_symbols(w, module)
                .into_iter()
                .filter(|n| !loaded.contains(n.as_str()))
                .map(|n| string_candidate(&n, CompletionKind::Function, sym.name_content, None))
                .collect()
        }
    }
}

/// Top-level public names of a loaded file (HG `StarlarkLoadReference.getVariants`; private names are skipped
/// because they cannot be loaded).
fn loaded_file_symbols(w: &dyn World, module: &str) -> Vec<String> {
    let Some((path, parsed)) = xfile::loaded_file(w, module, None) else { return Vec::new() };
    let other = xfile::analysis_of(&path, &parsed);
    let Some(root) = other.scopes.first() else { return Vec::new() };
    let mut names: Vec<String> = root
        .by_name
        .iter()
        .filter(|(n, ids)| {
            !n.starts_with('_')
                && ids.iter().any(|&id| {
                    other.binding(id).is_some_and(|b| b.for_ix.is_none() && !matches!(b.kind, BindKind::Load { .. }))
                })
        })
        .map(|(n, _)| n.clone())
        .collect();
    names.sort();
    names
}

fn bzl_label_candidates(w: &dyn World, prefix: &str, content: TextRange) -> Vec<CompletionCandidate> {
    w.bzl_labels(prefix, LIMIT).into_iter().map(|l| string_candidate(&l, CompletionKind::File, content, None)).collect()
}

/// The part of a string's value before the caret (exact when the literal has no escapes).
fn prefix_of(value: &str, content: TextRange, offset: u32) -> String {
    let n = offset.saturating_sub(content.start) as usize;
    if value.len() as u64 == u64::from(content.len()) {
        value.get(..n.min(value.len())).unwrap_or(value).to_string()
    } else {
        value.to_string()
    }
}

// --- strings ------------------------------------------------------------------------------------------------------

fn string_completions(p: &Parse, w: &dyn World, c: &StrCtx<'_>, offset: u32) -> Vec<CompletionCandidate> {
    let content = c.lit.content_range;
    let prefix = prefix_of(&c.lit.value, content, offset);
    if !c.in_list && c.arg_name == Some("name") {
        return Vec::new();
    }
    // use_extension("<label>", "<name>")
    if let Some(call) = c.call
        && util::callee_name(call).as_deref() == Some("use_extension")
        && !c.in_list
    {
        return match c.positional {
            Some(0) => bzl_label_candidates(w, &prefix, content),
            Some(1) => match call.args.first() {
                Some(Arg::Positional(Expr::Str(m))) => loaded_file_symbols(w, &m.value)
                    .into_iter()
                    .map(|n| string_candidate(&n, CompletionKind::Value, content, None))
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
    }
    if c.in_list && matches!(c.arg_name, Some("visibility" | "default_visibility")) {
        return visibility_candidates(w, &prefix, content);
    }
    let file_location =
        (c.in_list && c.arg_name.is_some_and(|n| FILE_ARGS.contains(&n))) || (!c.in_list && c.arg_name == Some("src"));
    let mut out = Vec::new();
    if file_location {
        let dir = util::dir_of(w.file_path());
        for f in w.package_files(dir, LIMIT) {
            out.push(string_candidate(&f, CompletionKind::File, content, Some(format!("1_{f}"))));
        }
    }
    if c.in_list {
        out.extend(target_candidates(p, w, c, &prefix, content));
    }
    out
}

/// Local targets (`:name`, relative-first) and synced/queried targets.
fn target_candidates(
    p: &Parse,
    w: &dyn World,
    c: &StrCtx<'_>,
    prefix: &str,
    content: TextRange,
) -> Vec<CompletionCandidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let own = c.call.and_then(|call| query::named_arg(call, "name")).and_then(Expr::as_str).map(|s| s.value.as_str());
    if gd_starlark_syntax::file_kind(w.file_path()) == gd_starlark_syntax::FileKind::Build
        && (prefix.is_empty() || prefix.starts_with(':'))
    {
        for rc in query::top_level_calls(&p.file) {
            let Some(name) = rc.name.map(|n| n.value.as_str()) else { continue };
            if Some(name) == own || name.is_empty() {
                continue;
            }
            let label = format!(":{name}");
            if seen.insert(label.clone()) {
                let mut cand = string_candidate(&label, CompletionKind::Value, content, Some(format!("2_{label}")));
                cand.detail = Some(rc.callee_name.to_string());
                out.push(cand);
            }
        }
    }
    // The enclosing target, as the index may answer it (`:own`, `//pkg:own`, `@//pkg:own`, `@@//pkg:own`): never a
    // dependency of itself.
    let own_labels = match own.filter(|o| !o.is_empty()) {
        Some(o) if gd_starlark_syntax::file_kind(w.file_path()) == gd_starlark_syntax::FileKind::Build => {
            own_target_labels(w, o)
        }
        _ => Vec::new(),
    };
    for t in w.target_labels(prefix, LIMIT) {
        if own_labels.contains(&t.label) {
            continue;
        }
        if seen.insert(t.label.clone()) {
            let mut cand = string_candidate(&t.label, CompletionKind::Value, content, Some(format!("3_{}", t.label)));
            cand.detail = Some(t.kind.clone());
            out.push(cand);
        }
    }
    out
}

/// The forms of the label of target `own` declared in the analysed BUILD file.
fn own_target_labels(w: &dyn World, own: &str) -> Vec<String> {
    let mut out = vec![format!(":{own}")];
    if let Some(file) = w.file_label(w.file_path())
        && let Some((pkg, _)) = file.rsplit_once(':')
    {
        let canonical = format!("{pkg}:{own}");
        out.push(w.label_display(&canonical));
        if let Some(rest) = canonical.strip_prefix("@@//") {
            out.push(format!("//{rest}"));
            out.push(format!("@//{rest}"));
        }
        out.push(canonical);
    }
    out
}

/// `//visibility:public|private` first, then `//pkg:__pkg__` / `//pkg:__subpackages__` built from the packages of
/// known targets (fixing HG's quirk of building them from target labels), then the targets themselves.
fn visibility_candidates(w: &dyn World, prefix: &str, content: TextRange) -> Vec<CompletionCandidate> {
    let mut out = Vec::new();
    for v in ["//visibility:public", "//visibility:private"] {
        out.push(string_candidate(v, CompletionKind::Value, content, Some(format!("0_{v}"))));
    }
    let pkg_prefix = prefix.split(':').next().unwrap_or("");
    let targets = w.target_labels(pkg_prefix, LIMIT);
    let mut packages: Vec<String> =
        targets.iter().filter_map(|t| t.label.rsplit_once(':').map(|(pkg, _)| pkg.to_string())).collect();
    packages.sort();
    packages.dedup();
    for pkg in packages {
        for suffix in ["__pkg__", "__subpackages__"] {
            let v = format!("{pkg}:{suffix}");
            out.push(string_candidate(&v, CompletionKind::Value, content, Some(format!("1_{v}"))));
        }
    }
    for t in targets {
        out.push(string_candidate(&t.label, CompletionKind::Value, content, Some(format!("2_{}", t.label))));
    }
    out
}

// --- identifiers ----------------------------------------------------------------------------------------------------

/// Where an identifier is (being) typed.
enum Pos<'p> {
    /// After `.`: the object.
    Member(&'p Expr),
    /// Parameter name after `*` / `**` in a `def`.
    StarParam(&'p str),
    /// A binding position (no completion).
    Binding,
    /// An expression; `statement` = HG `isInStatementPosition`; `arg_call` = positional argument slot of a call.
    Expr { statement: bool, arg_call: Option<&'p CallExpr> },
}

fn ident_completions(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<CompletionCandidate> {
    let pos = classify(p, a, offset);
    match pos {
        Pos::Binding => Vec::new(),
        Pos::StarParam(s) => vec![candidate(if s == "**" { "kwargs" } else { "args" }, CompletionKind::Variable)],
        Pos::Member(obj) => match nav::struct_args(p, a, obj) {
            Some(args) => {
                args.iter().filter_map(|x| x.name()).map(|n| candidate(&n.name, CompletionKind::Field)).collect()
            }
            None => Vec::new(),
        },
        Pos::Expr { statement, arg_call } => {
            let mut out = Vec::new();
            if let Some(call) = arg_call {
                out.extend(argument_completions(p, a, w, call));
            }
            let env = util::env_of(a.file_kind());
            out.extend(function_candidates(w.builtins(), env, statement));
            let globals: HashSet<String> = out.iter().map(|c| c.label.clone()).collect();
            let current = a.ref_at(offset).map(|r| r.range);
            for (name, id) in a.visible_names(completion_scope(p, a, offset), offset) {
                if globals.contains(&name) {
                    continue;
                }
                let Some(b) = a.binding(id) else { continue };
                if Some(b.range) == current {
                    continue;
                }
                let kind = match b.kind {
                    BindKind::Def => CompletionKind::Function,
                    BindKind::Load { .. } => CompletionKind::Function,
                    _ => CompletionKind::Variable,
                };
                let mut c = candidate(&name, kind);
                c.detail = Some(
                    match b.kind {
                        BindKind::Def => "def",
                        BindKind::Load { .. } => "load",
                        BindKind::Param(_) => "parameter",
                        _ => "variable",
                    }
                    .to_string(),
                );
                out.push(c);
            }
            out
        }
    }
}

/// HG `StarlarkArgumentCompletionContributor`: parameters of the called builtin (snippets), else the named
/// parameters of the called user function (`name = `), minus those already passed.
fn argument_completions(p: &Parse, a: &Analysis, w: &dyn World, call: &CallExpr) -> Vec<CompletionCandidate> {
    let already: Vec<&str> = call.args.iter().filter_map(|x| x.name()).map(|n| n.name.as_str()).collect();
    match calls::help_target(p, a, w, call) {
        Some(Callee::Builtin(f)) => {
            let mut out = argument_candidates(f, &already);
            // Extension: a rule's `name` is always a string (HG inserts `name = ,` when the data has no default).
            for c in &mut out {
                if c.label == "name" && c.insert == "name = $0," {
                    c.insert = "name = \"$0\",".to_string();
                }
            }
            out
        }
        Some(Callee::User(u)) => u
            .sig
            .params
            .iter()
            .filter(|s| s.named && s.kind == gd_builtins::ParamKind::Normal && !already.contains(&s.name.as_str()))
            .enumerate()
            .map(|(i, s)| CompletionCandidate {
                label: format!("{} =", s.name),
                insert: format!("{} = ", s.name),
                kind: CompletionKind::Property,
                sort: Some(format!("{ARGUMENT_SORT_PREFIX}{i:03}_{}", s.name)),
                filter: Some(s.name.clone()),
                ..candidate(&s.name, CompletionKind::Property)
            })
            .collect(),
        None => Vec::new(),
    }
}

fn classify<'p>(p: &'p Parse, a: &Analysis, offset: u32) -> Pos<'p> {
    let path = query::path_at(&p.file, offset);
    // An identifier at the caret.
    if let Some(r) = a.ref_at(offset) {
        if let Some(b) = r.own.and_then(|o| a.binding(o)) {
            return match b.kind {
                BindKind::Param(ParamKind::Varargs) => Pos::StarParam("*"),
                BindKind::Param(ParamKind::Kwargs) => Pos::StarParam("**"),
                _ => Pos::Binding,
            };
        }
        // Positional argument or statement position.
        let ident_ix = path.iter().rposition(|x| matches!(x, NodeRef::Expr(Expr::Ident(i)) if i.range == r.range));
        if let Some(ix) = ident_ix {
            let parent = ix.checked_sub(1).and_then(|j| path.get(j)).copied();
            let grand = ix.checked_sub(2).and_then(|j| path.get(j)).copied();
            let statement = match (parent, grand) {
                (Some(NodeRef::Stmt(Stmt::Expr(_))), _) => true,
                (Some(NodeRef::Expr(Expr::Call(c))), Some(NodeRef::Stmt(Stmt::Expr(_)))) => c.callee.range() == r.range,
                _ => false,
            };
            let arg_call = match (parent, grand) {
                (Some(NodeRef::Arg(Arg::Positional(_))), Some(NodeRef::Expr(Expr::Call(c)))) => Some(c),
                _ => None,
            };
            return Pos::Expr { statement, arg_call };
        }
        return Pos::Expr { statement: false, arg_call: None };
    }
    // Member access `x.na|` or `x.|`.
    for n in path.iter().rev() {
        if let NodeRef::Expr(Expr::Dot(d)) = n {
            let after_dot = d.object.range().end <= offset;
            if after_dot {
                return Pos::Member(&d.object);
            }
        }
    }
    // Parameter names: binding positions, except after `*` / `**` (HG `StarlarkParamsCompletionContributor`).
    for n in path.iter().rev() {
        if let NodeRef::Param(prm) = n {
            return match prm.kind {
                ParamKind::Varargs | ParamKind::KwOnlyMarker if prm.default.is_none() => Pos::StarParam("*"),
                ParamKind::Kwargs => Pos::StarParam("**"),
                _ if prm.name.as_ref().is_some_and(|i| i.range.contains_inclusive(offset)) => Pos::Binding,
                _ => Pos::Expr { statement: false, arg_call: None },
            };
        }
        if let NodeRef::Arg(Arg::Named { name, .. }) = n
            && name.range.contains_inclusive(offset)
        {
            return Pos::Binding;
        }
    }
    // An empty slot: the previous significant token decides.
    let prev = p
        .tokens
        .iter()
        .take_while(|t| t.range.end <= offset)
        .filter(|t| !t.kind.is_trivia() && t.kind != TokenKind::Newline)
        .last();
    if prev.is_some_and(|t| t.kind == TokenKind::Dot) {
        return Pos::Binding;
    }
    if let Some((call, _)) = util::call_at(p, offset)
        && prev.is_some_and(|t| t.kind == TokenKind::Comma || t.kind == TokenKind::LParen)
        && !call.args.iter().any(|x| x.range().start < offset && offset < x.range().end)
    {
        return Pos::Expr { statement: false, arg_call: Some(call) };
    }
    let in_expr = path.iter().any(|n| match n {
        NodeRef::Expr(e) => e.range().start < offset && offset < e.range().end,
        NodeRef::Arg(_) | NodeRef::Param(_) => true,
        NodeRef::Stmt(s) => match s {
            Stmt::Assign(_) | Stmt::AugAssign(_) | Stmt::Return(_) | Stmt::Expr(_) => true,
            Stmt::If(i) => i.cond.as_ref().is_some_and(|c| c.range().end >= offset),
            Stmt::For(f) => f.iter.as_ref().is_some_and(|c| c.range().end >= offset),
            _ => false,
        },
    });
    let line_start = prev.is_none_or(|t| line_starts_after(p, t.range.end, offset));
    Pos::Expr { statement: line_start || !in_expr, arg_call: None }
}

/// The scope of a caret that may sit after the last token of a `def` body (`    return |`, or an indented empty
/// line below it): the innermost `def` / `lambda` whose range contains the caret, else one that ends before the caret
/// with only trivia in between and whose body indentation the caret line reaches.
fn completion_scope(p: &Parse, a: &Analysis, offset: u32) -> u32 {
    let base = a.scope_at(offset);
    let caret_col = caret_indent(p, offset);
    let mut best: Option<(u32, u32)> = None;
    for (i, s) in a.scopes.iter().enumerate() {
        if s.kind != ScopeKind::Def || s.range.end > offset || s.range.is_empty() {
            continue;
        }
        let lo = p.tokens.partition_point(|t| t.range.start < s.range.end);
        let hi = p.tokens.partition_point(|t| t.range.end <= offset);
        let between = p.tokens.get(lo..hi.max(lo)).unwrap_or_default();
        if between.iter().any(|t| !t.kind.is_trivia()) {
            continue;
        }
        let crosses_line = between.iter().any(|t| t.kind == TokenKind::Newline);
        let body_col = body_indent(p, a, crate::scope::ix(i));
        let inside = !crosses_line || matches!((caret_col, body_col), (Some(c), Some(b)) if c >= b);
        if inside && best.is_none_or(|(_, start)| s.range.start > start) {
            best = Some((crate::scope::ix(i), s.range.start));
        }
    }
    match (best, a.scope(base)) {
        (Some((i, start)), Some(b)) if start >= b.range.start => i,
        _ => base,
    }
}

/// Start of the line containing `offset` (end of the last line break before it).
fn line_start(p: &Parse, offset: u32) -> u32 {
    let hi = p.tokens.partition_point(|t| t.range.end <= offset);
    p.tokens
        .get(..hi)
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|t| t.kind == TokenKind::Newline)
        .map_or(0, |t| t.range.end)
}

/// Column of the caret when only whitespace precedes it on its line.
fn caret_indent(p: &Parse, offset: u32) -> Option<u32> {
    let start = line_start(p, offset);
    let lo = p.tokens.partition_point(|t| t.range.start < start);
    let hi = p.tokens.partition_point(|t| t.range.end <= offset);
    let only_ws = p.tokens.get(lo..hi.max(lo)).unwrap_or_default().iter().all(|t| t.kind == TokenKind::Whitespace);
    only_ws.then(|| offset - start)
}

/// Indentation column of the first statement of a `def` body.
fn body_indent(p: &Parse, a: &Analysis, scope: u32) -> Option<u32> {
    let s = a.scope(scope)?;
    let d = crate::util::find_def(&p.file, s.range)?;
    let first = d.body.first()?.range().start;
    Some(first - line_start(p, first))
}

/// Whether a line break separates `from` and `to`.
fn line_starts_after(p: &Parse, from: u32, to: u32) -> bool {
    let i = p.tokens.partition_point(|t| t.range.start < from);
    p.tokens.get(i..).unwrap_or_default().iter().take_while(|t| t.range.end <= to).any(|t| t.kind == TokenKind::Newline)
}
