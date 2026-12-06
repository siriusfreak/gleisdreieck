//! Hover and signature help (HG `documentation/*`, docs/DESIGN.md §4.7.3).

use crate::World;
use crate::calls::{self, Callee};
use crate::nav::{self, LoadPart};
use crate::scope::{Analysis, BindKind};
use crate::util;
use crate::xfile;
use gd_builtins::complete::ActiveArg;
use gd_core::{HoverContent, SignatureInfo, TextRange};
use gd_label::Resolved;
use gd_starlark_syntax::Parse;
use gd_starlark_syntax::ast::{Arg, CallExpr, Expr};
use gd_starlark_syntax::lexer::TokenKind;
use gd_starlark_syntax::query::{self, NodeRef};

/// Lines of a rule call shown in a hover.
const MAX_RULE_LINES: usize = 40;

fn code(s: &str) -> String {
    format!("```starlark\n{s}\n```")
}

fn user_hover(u: &calls::UserCallable) -> String {
    let mut s = code(&u.header);
    if let Some(d) = &u.doc {
        s.push_str("\n\n");
        s.push_str(d);
    }
    s
}

pub(crate) fn hover(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<HoverContent> {
    // load() symbols: the loaded definition.
    if let Some(LoadPart::Symbol(l, sym)) = nav::load_part_at(a, offset) {
        let (m, _, _) = l.module.as_ref()?;
        let md = loaded_symbol_hover(w, m, &sym.name)?;
        return Some(HoverContent { markdown: md, range: Some(sym.name_range) });
    }
    // Label strings resolving to a rule target: the rule call.
    if let Some(c) = util::string_at(p, offset) {
        if nav::is_name_or_visibility(&c) || gd_label::parse(&c.lit.value).is_err() {
            return None;
        }
        let md = rule_call_hover(w, &c.lit.value)?;
        return Some(HoverContent { markdown: md, range: Some(c.lit.range) });
    }
    let path = query::path_at(&p.file, offset);
    // Named argument names: builtin parameter docs / user parameter.
    for win in path.windows(2).rev() {
        if let [NodeRef::Expr(Expr::Call(call)), NodeRef::Arg(Arg::Named { name, .. })] = *win
            && name.range.contains_inclusive(offset)
        {
            return match calls::help_target(p, a, w, call)? {
                Callee::Builtin(f) => {
                    let param = f.param(&name.name)?;
                    Some(HoverContent { markdown: gd_builtins::docs::param_hover(f, param), range: Some(name.range) })
                }
                Callee::User(u) => {
                    let label = u.sig.params.iter().find(|s| s.name == name.name).map(|s| s.name.clone())?;
                    Some(HoverContent {
                        markdown: format!("{}\n\nParameter of `{}`.", code(&label), u.sig.name),
                        range: Some(name.range),
                    })
                }
            };
        }
    }
    let r = a.ref_at(offset)?;
    // Callees.
    if let Some(call) = path.iter().rev().find_map(|n| match *n {
        NodeRef::Expr(Expr::Call(c)) if c.callee.range() == r.range => Some(c),
        _ => None,
    }) {
        return match calls::help_target(p, a, w, call) {
            Some(Callee::Builtin(f)) => {
                Some(HoverContent { markdown: gd_builtins::docs::function_hover(f), range: Some(r.range) })
            }
            Some(Callee::User(u)) => Some(HoverContent { markdown: user_hover(&u), range: Some(r.range) }),
            None => binding_hover(p, a, w, r.target.or(r.own)?)
                .map(|md| HoverContent { markdown: md, range: Some(r.range) }),
        };
    }
    let id = r.target.or(r.own)?;
    let md = binding_hover(p, a, w, a.canon(id))?;
    Some(HoverContent { markdown: md, range: Some(r.range) })
}

fn binding_hover(p: &Parse, a: &Analysis, w: &dyn World, id: u32) -> Option<String> {
    let b = a.binding(id)?;
    match b.kind {
        BindKind::Def => {
            let d = util::find_def(&p.file, b.site)?;
            Some(user_hover(&calls::def_callable(d, None, w.document_text())))
        }
        BindKind::Load { load_ix, sym_ix } => {
            let l = a.loads.get(load_ix as usize)?;
            let sym = l.symbols.get(sym_ix as usize)?;
            let (m, _, _) = l.module.as_ref()?;
            loaded_symbol_hover(w, m, &sym.name).or_else(|| Some(code(&format!("load(\"{m}\", \"{}\")", sym.name))))
        }
        BindKind::Param(_) => Some(format!("{}\n\nParameter.", code(&b.name))),
        BindKind::Assign => {
            let asg = util::find_assign(&p.file, b.site)?;
            let value = asg.value.as_ref().map(|v| util::render_expr(v, 200)).unwrap_or_default();
            Some(code(&format!("{} = {value}", b.name)))
        }
        _ => Some(code(&b.name)),
    }
}

/// The definition of a symbol of a loaded file (def header + docstring, or `name = value`).
fn loaded_symbol_hover(w: &dyn World, module: &str, name: &str) -> Option<String> {
    let (path, parsed) = xfile::loaded_file(w, module, None)?;
    let other = xfile::analysis_of(&path, &parsed);
    let id = other.top_level(name)?;
    let (text, p2) = &*parsed;
    if let Some(u) = calls::callable_of_binding(&p2.file, &other, id, Some(&path), Some(text), w, 0) {
        return Some(user_hover(&u));
    }
    let b = other.binding(id)?;
    let src = util::slice(text, b.site);
    let first: Vec<&str> = src.lines().take(MAX_RULE_LINES).collect();
    (!first.is_empty()).then(|| code(&first.join("\n")))
}

/// HG `BazelRuleCallDocumentationTarget`: the rule call a label resolves to (first lines) and its location.
fn rule_call_hover(w: &dyn World, label: &str) -> Option<String> {
    let Resolved::Target { build_file, name } = w.resolve_label(label, false) else { return None };
    let parsed = w.read_parsed(&build_file)?;
    let (text, p) = &*parsed;
    let t = query::build_targets(p, text).into_iter().find(|t| t.name == name)?;
    let src = util::slice(text, t.call_range);
    let lines: Vec<&str> = src.lines().collect();
    let mut body = lines.iter().take(MAX_RULE_LINES).copied().collect::<Vec<_>>().join("\n");
    if lines.len() > MAX_RULE_LINES {
        body.push_str("\n…");
    }
    Some(format!("{}\n\n`{}` in `{}`", code(&body), t.kind, build_file))
}

/// Index of the argument slot at `offset` (commas at depth 0 between the parentheses before the caret).
fn arg_slot(p: &Parse, call: &CallExpr, offset: u32) -> usize {
    let mut depth = 0i32;
    let mut slot = 0usize;
    let i = p.tokens.partition_point(|t| t.range.start < call.lparen.end);
    for t in p.tokens.get(i..).unwrap_or_default() {
        if t.range.start >= offset {
            break;
        }
        match t.kind {
            k if k.is_open_bracket() => depth += 1,
            k if k.is_close_bracket() => depth -= 1,
            TokenKind::Comma if depth == 0 => slot += 1,
            _ => {}
        }
    }
    slot
}

/// The active argument at `offset` (named argument name, or the positional index).
pub(crate) fn active_arg(p: &Parse, call: &CallExpr, offset: u32) -> ActiveArg {
    let slot = arg_slot(p, call, offset);
    match call.args.get(slot) {
        Some(Arg::Named { name, .. }) => ActiveArg::Named(name.name.clone()),
        Some(Arg::Star(..) | Arg::StarStar(..)) => ActiveArg::None,
        _ => {
            if call.args.iter().take(slot).any(|a| !matches!(a, Arg::Positional(_))) {
                return ActiveArg::None;
            }
            ActiveArg::Positional(crate::scope::ix(slot))
        }
    }
}

pub(crate) fn signature_help(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<SignatureInfo> {
    let (call, _) = util::call_at(p, offset)?;
    let active = active_arg(p, call, offset);
    match calls::help_target(p, a, w, call)? {
        Callee::Builtin(f) => Some(gd_builtins::complete::signature(f, active)),
        Callee::User(u) => {
            let d = def_params(p, &u, w);
            let labels: Vec<String> = d.unwrap_or_else(|| u.sig.params.iter().map(|s| s.name.clone()).collect());
            let label = format!("{}({})", u.sig.name, labels.join(", "));
            let active_param = match &active {
                ActiveArg::None => None,
                ActiveArg::Positional(n) => u
                    .sig
                    .params
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.positional && s.kind == gd_builtins::ParamKind::Normal)
                    .nth(*n as usize)
                    .map(|(i, _)| i)
                    .or_else(|| u.sig.params.iter().position(|s| s.kind == gd_builtins::ParamKind::VarArgs)),
                ActiveArg::Named(n) => u
                    .sig
                    .params
                    .iter()
                    .position(|s| s.binds_keyword(n))
                    .or_else(|| u.sig.params.iter().position(|s| s.kind == gd_builtins::ParamKind::KwArgs)),
            };
            Some(SignatureInfo {
                label,
                doc_markdown: u.doc.clone(),
                params: labels.into_iter().map(|l| (l, None)).collect(),
                active_param: active_param.map(crate::scope::ix),
            })
        }
    }
}

/// Parameter labels (`a`, `b = 1`, `*args`) of a user callable, aligned with its signature's parameters.
fn def_params(p: &Parse, u: &calls::UserCallable, w: &dyn World) -> Option<Vec<String>> {
    let params = match &u.path {
        None => find_params(&p.file, u.range)?,
        Some(path) => {
            let parsed = w.read_parsed(path)?;
            return find_params(&parsed.1.file, u.range);
        }
    };
    Some(params)
}

fn find_params(f: &gd_starlark_syntax::ast::File, range: TextRange) -> Option<Vec<String>> {
    if let Some(d) = util::find_def(f, range) {
        return Some(d.params.iter().filter(|x| x.name.is_some()).map(calls::param_label).collect());
    }
    let mut found = None;
    util::for_each_expr(f, &mut |e| {
        if found.is_none()
            && let Expr::Lambda(l) = e
            && l.range == range
        {
            found = Some(l.params.iter().filter(|x| x.name.is_some()).map(calls::param_label).collect());
        }
    });
    found
}
