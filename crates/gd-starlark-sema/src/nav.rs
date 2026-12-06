//! Go to definition, document highlights and document links (HG `references/*`, docs/DESIGN.md §4.7.3).

use crate::calls;
use crate::diag;
use crate::scope::{Analysis, BindKind, LoadInfo, LoadSym};
use crate::util::{self, StrCtx};
use crate::xfile;
use crate::{DefTarget, World};
use gd_core::TextRange;
use gd_label::Resolved;
use gd_starlark_syntax::Parse;
use gd_starlark_syntax::ast::{Arg, CallExpr, Expr};
use gd_starlark_syntax::query::{self, NodeRef};

/// Maximum number of files a `glob` callee navigates to.
const MAX_GLOB_TARGETS: usize = 50;
/// Maximum number of document links per file.
const MAX_LINKS: usize = 2000;

/// The part of a `load` statement at an offset.
pub(crate) enum LoadPart<'a> {
    Module(&'a LoadInfo),
    Symbol(&'a LoadInfo, &'a LoadSym),
}

pub(crate) fn load_part_at(a: &Analysis, offset: u32) -> Option<LoadPart<'_>> {
    let l = a.loads.iter().find(|l| l.stmt.contains_inclusive(offset))?;
    if let Some((_, lit, _)) = &l.module
        && lit.contains_inclusive(offset)
    {
        return Some(LoadPart::Module(l));
    }
    let sym = l
        .symbols
        .iter()
        .find(|s| s.name_range.contains_inclusive(offset) || (s.named && s.local_range.contains_inclusive(offset)))?;
    Some(LoadPart::Symbol(l, sym))
}

/// Strings that are not label references (HG `BazelLabelReference.isInNameArgument`, `StarlarkVisibilityReference`).
pub(crate) fn is_name_or_visibility(c: &StrCtx<'_>) -> bool {
    (!c.in_list && c.arg_name == Some("name"))
        || (c.in_list && matches!(c.arg_name, Some("visibility" | "default_visibility")))
}

pub(crate) fn definition(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<DefTarget> {
    if let Some(part) = load_part_at(a, offset) {
        return match part {
            LoadPart::Module(l) => {
                l.module.as_ref().map(|(m, _, _)| xfile::label_targets(w, m, true)).unwrap_or_default()
            }
            LoadPart::Symbol(l, sym) => {
                let Some((m, _, _)) = &l.module else { return Vec::new() };
                xfile::loaded_symbol(w, m, &sym.name, None)
                    .map(|(path, range)| vec![DefTarget { path, range: Some(range) }])
                    .unwrap_or_default()
            }
        };
    }
    if let Some(c) = util::string_at(p, offset) {
        return string_definition(w, &c);
    }
    // `a.b` on a `struct(...)` assignment.
    if let Some(t) = struct_field_target(p, a, w, offset) {
        return vec![t];
    }
    // Named argument → parameter of the called user function (or its `**kwargs`).
    if let Some(t) = named_argument_target(p, a, w, offset) {
        return vec![t];
    }
    let Some(r) = a.ref_at(offset) else { return Vec::new() };
    let here = w.file_path().to_string();
    if r.own.is_some() {
        // A binding occurrence navigates to the binding it re-binds.
        return r
            .own
            .and_then(|b| a.binding(b))
            .and_then(|b| b.first)
            .and_then(|f| a.binding(f))
            .map(|f| vec![DefTarget { path: here, range: Some(f.range) }])
            .unwrap_or_default();
    }
    // Callee specials: overrides → `bazel_dep`, `glob` → matched files.
    if let Some(call) = call_with_callee(p, r.range) {
        match util::callee_name(call).as_deref() {
            Some("archive_override" | "git_override") => {
                if let Some(dep) = diag::matching_bazel_dep(&p.file, call) {
                    return vec![DefTarget { path: here, range: Some(dep.range) }];
                }
            }
            Some("glob") if r.target.is_none() => return glob_targets(w, call),
            _ => {}
        }
    }
    let Some(id) = r.target else { return Vec::new() };
    let Some(b) = a.binding(id) else { return Vec::new() };
    if let BindKind::Load { load_ix, sym_ix } = b.kind
        && let Some(l) = a.loads.get(load_ix as usize)
        && let Some(sym) = l.symbols.get(sym_ix as usize)
        && let Some((m, _, _)) = &l.module
        && let Some((path, range)) = xfile::loaded_symbol(w, m, &sym.name, None)
    {
        return vec![DefTarget { path, range: Some(range) }];
    }
    vec![DefTarget { path: here, range: Some(b.range) }]
}

fn string_definition(w: &dyn World, c: &StrCtx<'_>) -> Vec<DefTarget> {
    if is_name_or_visibility(c) {
        return Vec::new();
    }
    if let Some(call) = c.call
        && util::callee_name(call).as_deref() == Some("use_extension")
        && !c.in_list
    {
        match c.positional {
            Some(0) => return xfile::label_targets(w, &c.lit.value, true),
            Some(1) => {
                let module = call.args.first().and_then(|a| match a {
                    Arg::Positional(Expr::Str(s)) => Some(s.value.as_str()),
                    _ => None,
                });
                return module
                    .and_then(|m| xfile::loaded_symbol(w, m, &c.lit.value, None))
                    .map(|(path, range)| vec![DefTarget { path, range: Some(range) }])
                    .unwrap_or_default();
            }
            _ => {}
        }
    }
    if gd_label::parse(&c.lit.value).is_err() {
        return Vec::new();
    }
    xfile::label_targets(w, &c.lit.value, false)
}

/// The call whose callee is exactly the name at `range`.
fn call_with_callee(p: &Parse, range: TextRange) -> Option<&CallExpr> {
    let path = query::path_at(&p.file, range.start);
    path.iter().rev().find_map(|n| match *n {
        NodeRef::Expr(Expr::Call(c)) if c.callee.range() == range => Some(c),
        _ => None,
    })
}

fn glob_targets(w: &dyn World, call: &CallExpr) -> Vec<DefTarget> {
    let Some((spec, _)) = diag::glob_spec(call) else { return Vec::new() };
    let dir = util::dir_of(w.file_path()).to_string();
    w.glob(&dir, &spec)
        .unwrap_or_default()
        .into_iter()
        .take(MAX_GLOB_TARGETS)
        .map(|rel| DefTarget { path: gd_core::paths::join(&dir, &rel), range: None })
        .collect()
}

/// HG `StarlarkQualifiedReferenceExpressionReference`: `s.f` where `s = struct(f = …)` → the `f` argument (or what
/// its value references).
fn struct_field_target(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<DefTarget> {
    let path = query::path_at(&p.file, offset);
    let dot = path.iter().rev().find_map(|n| match *n {
        NodeRef::Expr(Expr::Dot(d)) => d.name.as_ref().filter(|i| i.range.contains_inclusive(offset)).map(|i| (d, i)),
        _ => None,
    })?;
    let (d, field) = dot;
    let args = struct_args(p, a, &d.object)?;
    let arg = args.iter().find(|x| x.name().is_some_and(|n| n.name == field.name))?;
    let here = w.file_path().to_string();
    if let Arg::Named { value: Expr::Ident(v), .. } = arg
        && let Some(t) = a.ref_at(v.range.start).and_then(|r| r.target).and_then(|t| a.binding(t))
    {
        return Some(DefTarget { path: here, range: Some(t.range) });
    }
    Some(DefTarget { path: here, range: arg.name().map(|n| n.range) })
}

/// The arguments of the `struct(...)` call an expression stands for: a name assigned from it, or `a.b` where `b` of
/// struct `a` is such a name or call (HG `getStructArgumentList`, nested structs).
pub(crate) fn struct_args<'p>(p: &'p Parse, a: &Analysis, object: &Expr) -> Option<&'p [Arg]> {
    struct_args_depth(p, a, object, 0)
}

fn struct_args_depth<'p>(p: &'p Parse, a: &Analysis, object: &Expr, depth: u32) -> Option<&'p [Arg]> {
    if depth > 8 {
        return None;
    }
    match object.unparen() {
        Expr::Ident(obj) => {
            let target = a.ref_at(obj.range.start).filter(|r| r.range == obj.range)?.target?;
            let b = a.binding(target)?;
            if b.kind != BindKind::Assign {
                return None;
            }
            let asg = util::find_assign(&p.file, b.site)?;
            if !matches!(asg.targets.first(), Some(Expr::Ident(i)) if i.range == b.range) {
                return None;
            }
            value_struct_args(p, a, asg.value.as_ref()?, depth)
        }
        Expr::Dot(d) => {
            let field = d.name.as_ref()?;
            let args = struct_args_depth(p, a, &d.object, depth + 1)?;
            let value = args.iter().find_map(|x| match x {
                Arg::Named { name, value, .. } if name.name == field.name => Some(value),
                _ => None,
            })?;
            value_struct_args(p, a, value, depth)
        }
        _ => None,
    }
}

fn value_struct_args<'p>(p: &'p Parse, a: &Analysis, value: &'p Expr, depth: u32) -> Option<&'p [Arg]> {
    match value.unparen() {
        Expr::Call(c) if util::callee_name(c).as_deref() == Some("struct") => Some(&c.args),
        e @ Expr::Ident(_) => struct_args_depth(p, a, e, depth + 1),
        _ => None,
    }
}

/// HG `StarlarkNamedArgumentReference`: the parameter with the argument's name, else `**kwargs`.
fn named_argument_target(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<DefTarget> {
    let path = query::path_at(&p.file, offset);
    let (call, name) = path.windows(2).rev().find_map(|win| match *win {
        [NodeRef::Expr(Expr::Call(c)), NodeRef::Arg(Arg::Named { name, .. })]
            if name.range.contains_inclusive(offset) =>
        {
            Some((c, name))
        }
        _ => None,
    })?;
    let u = calls::user_callable(p, a, w, call)?;
    let range = u
        .param_ranges
        .iter()
        .find(|(n, _)| *n == name.name)
        .or_else(|| {
            let kw = u.sig.params.iter().find(|s| s.kind == gd_builtins::ParamKind::KwArgs)?;
            u.param_ranges.iter().find(|(n, _)| *n == kw.name)
        })
        .map(|(_, r)| *r)?;
    Some(DefTarget { path: u.path.unwrap_or_else(|| w.file_path().to_string()), range: Some(range) })
}

pub(crate) fn document_highlights(_p: &Parse, a: &Analysis, offset: u32) -> Vec<(TextRange, bool)> {
    let Some(r) = a.ref_at(offset) else { return Vec::new() };
    let Some(sym) = a.symbol_of(r) else { return vec![(r.range, r.own.is_some())] };
    a.occurrences(sym)
}

pub(crate) fn document_links(p: &Parse, w: &dyn World) -> Vec<(TextRange, String)> {
    let mut out = Vec::new();
    let mut lits: Vec<(TextRange, &str, bool)> = Vec::new();
    util::for_each_stmt(&p.file, |s, _| {
        if let gd_starlark_syntax::ast::Stmt::Load(l) = s
            && let Some(m) = &l.module
        {
            lits.push((m.content_range, m.value.as_str(), true));
        }
    });
    let mut strings: Vec<&gd_starlark_syntax::ast::StrLit> = Vec::new();
    util::for_each_expr(&p.file, &mut |e| {
        if let Expr::Str(s) = e {
            strings.push(s);
        }
    });
    // One pass for the argument contexts (a `string_at` per literal would be quadratic in the file size).
    let contexts = util::arg_string_contexts(&p.file);
    for s in strings {
        if !contexts.get(&s.range).is_some_and(is_name_or_visibility) {
            lits.push((s.content_range, s.value.as_str(), false));
        }
    }
    for (range, value, in_load) in lits {
        if out.len() >= MAX_LINKS {
            break;
        }
        if value.is_empty() || value.len() > 512 || value.chars().any(char::is_whitespace) {
            continue;
        }
        if gd_label::parse(value).is_err() {
            continue;
        }
        if let Resolved::File(path) = w.resolve_label(value, in_load) {
            out.push((range, path));
        }
    }
    out.sort_by_key(|(r, _)| r.start);
    out
}
