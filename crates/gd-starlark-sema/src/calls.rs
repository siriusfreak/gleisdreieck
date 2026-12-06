//! Call signatures and call validation (HG `StarlarkFunctionCallValidationInspection`, `StarlarkFunctionInfoProvider`,
//! `StarlarkCallableResolver`; research note §14.1).

use crate::messages as msg;
use crate::scope::{Analysis, BindKind};
use crate::util;
use crate::xfile;
use crate::{CallSignature, SigParam, World};
use gd_builtins::ParamKind as BParamKind;
use gd_core::{Diag, Severity, TextRange};
use gd_starlark_syntax::Parse;
use gd_starlark_syntax::ast::{Arg, CallExpr, DefStmt, Expr, File, Param, ParamKind};
use std::collections::HashSet;

fn diag(range: TextRange, message: impl Into<String>) -> Diag {
    Diag::new(range, Severity::Error, crate::codes::CALL_VALIDATION, message)
}

impl SigParam {
    /// HG `hasNameOrAlias`; `*args` / `**kwargs` are never bound by keyword.
    pub(crate) fn binds_keyword(&self, name: &str) -> bool {
        self.kind == BParamKind::Normal && (self.name == name || self.aliases.iter().any(|a| a == name))
    }
}

/// The signature of a builtin with its doc summary (signature help, public API).
pub(crate) fn from_builtin(f: &gd_builtins::Function) -> CallSignature {
    let mut sig = params_of_builtin(f);
    sig.doc_markdown = f.doc_html.as_deref().map(gd_builtins::docs::summary).filter(|d| !d.is_empty());
    sig
}

/// The signature of a builtin without documentation: call validation never reads the doc, and converting the HTML
/// of a rule to Markdown costs tens of µs per call (review:editor finding on native rule calls).
pub(crate) fn params_of_builtin(f: &gd_builtins::Function) -> CallSignature {
    CallSignature {
        name: f.name.clone(),
        params: f
            .params
            .iter()
            .map(|p| SigParam {
                name: p.bare_name().to_string(),
                kind: p.kind,
                required: p.required,
                positional: p.positional,
                named: p.named,
                aliases: p.aliases.clone(),
            })
            .collect(),
        doc_markdown: None,
    }
}

/// HG `StarlarkCallableFunctionInfoProvider.getSignature` over a `def` / `lambda` parameter list.
pub(crate) fn from_params(name: &str, params: &[Param], doc: Option<String>) -> CallSignature {
    let mut keyword_only = false;
    let mut out = Vec::new();
    for p in params {
        let pname = p.name.as_ref().map(|n| n.name.clone()).filter(|n| !n.is_empty());
        let sig = |kind, required, positional, named| {
            pname.clone().map(|name| SigParam { name, kind, required, positional, named, aliases: Vec::new() })
        };
        match p.kind {
            ParamKind::KwOnlyMarker => keyword_only = true,
            ParamKind::Varargs => {
                out.extend(sig(BParamKind::VarArgs, false, true, false));
                keyword_only = true;
            }
            ParamKind::Kwargs => out.extend(sig(BParamKind::KwArgs, false, false, true)),
            ParamKind::Mandatory => out.extend(sig(BParamKind::Normal, true, !keyword_only, true)),
            ParamKind::Optional => out.extend(sig(BParamKind::Normal, false, !keyword_only, true)),
        }
    }
    CallSignature { name: name.to_string(), params: out, doc_markdown: doc }
}

/// Argument order checks (HG `validateOrder`), done for every call.
pub(crate) fn validate_order(call: &CallExpr) -> Vec<Diag> {
    let mut out = Vec::new();
    let (mut seen_named, mut seen_star, mut seen_kw_star) = (false, false, false);
    for arg in &call.args {
        match arg {
            Arg::Positional(e) => {
                if seen_named || seen_star || seen_kw_star {
                    out.push(diag(e.range(), msg::CALL_POSITIONAL_AFTER_KEYWORD_OR_STAR));
                }
            }
            Arg::Named { range, .. } => {
                if seen_kw_star {
                    out.push(diag(*range, msg::CALL_ARGUMENT_AFTER_KWARGS));
                }
                seen_named = true;
            }
            Arg::StarStar(_, range) => {
                if seen_kw_star {
                    out.push(diag(*range, msg::CALL_MULTIPLE_KWARGS_UNPACKING));
                }
                seen_kw_star = true;
            }
            Arg::Star(_, range) => {
                if seen_kw_star {
                    out.push(diag(*range, msg::CALL_STAR_AFTER_KWARGS));
                }
                seen_star = true;
            }
        }
    }
    out
}

/// HG `validateAgainstSignature` (research note §14.1, ported verbatim). Missing arguments are reported on the
/// callee.
pub(crate) fn validate_against(sig: &CallSignature, call: &CallExpr) -> Vec<Diag> {
    let mut out = Vec::new();
    let positional: Vec<&SigParam> = sig.params.iter().filter(|p| p.positional).collect();
    let mut expected = positional.first().copied();
    let mut next_ix = 1usize;
    let mut only_keywords = false;
    let (mut unknown_positional, mut unknown_keywords, mut kwargs_found) = (false, false, false);
    let mut matched: Vec<String> = Vec::new();
    let mut named_args: HashSet<String> = HashSet::new();
    let accepts_kwargs = sig.params.iter().any(|p| p.kind == BParamKind::KwArgs);
    for arg in &call.args {
        match arg {
            Arg::Named { name, range, .. } => {
                let arg_name = name.name.as_str();
                if arg_name.is_empty() {
                    continue;
                }
                let param = sig.params.iter().find(|p| p.binds_keyword(arg_name));
                let param_name = param.map_or(arg_name, |p| p.name.as_str());
                if param.is_none() && !accepts_kwargs {
                    out.push(diag(name.range, msg::call_named_parameter_not_found(arg_name)));
                } else if matched.iter().any(|m| m == param_name) {
                    let m = if named_args.contains(arg_name) {
                        msg::call_duplicate_named_argument(arg_name)
                    } else {
                        msg::call_multiple_values_for_parameter(param_name)
                    };
                    out.push(diag(*range, m));
                } else if param.is_some_and(|p| !p.named) {
                    out.push(diag(*range, msg::call_unnamed_arg_with_name(arg_name)));
                } else {
                    matched.push(param_name.to_string());
                    named_args.insert(arg_name.to_string());
                    if param.is_none() {
                        kwargs_found = true;
                    }
                }
                only_keywords = true;
            }
            Arg::Positional(e) => {
                if only_keywords {
                    continue;
                }
                let Some(p) = expected else {
                    out.push(diag(e.range(), msg::CALL_TOO_MANY_POSITIONAL));
                    continue;
                };
                matched.push(p.name.clone());
                if p.kind != BParamKind::VarArgs {
                    expected = positional.get(next_ix).copied();
                    next_ix += 1;
                }
            }
            Arg::Star(..) => {
                only_keywords = true;
                unknown_positional = true;
            }
            Arg::StarStar(..) => {
                only_keywords = true;
                unknown_keywords = true;
            }
        }
    }
    let missing: Vec<&str> = sig
        .params
        .iter()
        .filter(|p| p.required)
        .filter(|p| !matched.contains(&p.name))
        .filter(|p| !(p.kind == BParamKind::KwArgs && kwargs_found))
        .filter(|p| !(p.positional && unknown_positional))
        .filter(|p| !(p.named && unknown_keywords))
        .map(|p| p.name.as_str())
        .collect();
    if !missing.is_empty() {
        out.push(diag(call.callee.range(), msg::call_missing_required_argument(&missing.join(", "))));
    }
    out
}

pub(crate) fn validate_call(sig: &CallSignature, call: &CallExpr) -> Vec<Diag> {
    let mut out = validate_order(call);
    out.extend(validate_against(sig, call));
    out
}

/// A resolved callee.
pub(crate) enum Callee<'w> {
    /// A builtin of the project's version.
    Builtin(&'w gd_builtins::Function),
    /// A user `def` or `lambda` (in this file or a loaded one).
    User(UserCallable),
}

/// A user callable and where it is defined.
pub(crate) struct UserCallable {
    pub sig: CallSignature,
    /// File of the definition; `None` = this document.
    pub path: Option<String>,
    /// Range of the definition (`def` statement or lambda).
    pub range: TextRange,
    /// `def name(params)` header.
    pub header: String,
    /// Docstring.
    pub doc: Option<String>,
    /// Parameter names and their ranges (in [`UserCallable::path`]).
    pub param_ranges: Vec<(String, TextRange)>,
}

fn param_ranges(params: &[Param]) -> Vec<(String, TextRange)> {
    params.iter().filter_map(|p| p.name.as_ref()).map(|n| (n.name.clone(), n.range)).collect()
}

/// The binding a callee name resolves to in this file.
pub(crate) fn callee_binding(a: &Analysis, call: &CallExpr) -> Option<u32> {
    let Expr::Ident(i) = call.callee.as_ref() else { return None };
    a.ref_at(i.range.start).filter(|r| r.range == i.range && r.own.is_none()).and_then(|r| r.target)
}

/// HG `StarlarkCallableResolver.resolve`: a lambda callee, or a name resolving to a `def`, to `x = lambda …`, or
/// through `load` to one of those in the loaded file.
pub(crate) fn user_callable(p: &Parse, a: &Analysis, w: &dyn World, call: &CallExpr) -> Option<UserCallable> {
    if let Expr::Lambda(l) = call.callee.unparen() {
        return Some(UserCallable {
            sig: from_params("lambda", &l.params, None),
            path: None,
            range: l.range,
            header: lambda_header(&l.params),
            doc: None,
            param_ranges: param_ranges(&l.params),
        });
    }
    if util::callee_name(call).as_deref() == Some("glob") {
        return None;
    }
    let b = callee_binding(a, call)?;
    callable_of_binding(&p.file, a, b, None, w.document_text(), w, 0)
}

/// The callable a binding stands for (following loads up to a few hops).
pub(crate) fn callable_of_binding(
    file: &File,
    a: &Analysis,
    id: u32,
    path: Option<&str>,
    text: Option<&str>,
    w: &dyn World,
    depth: u32,
) -> Option<UserCallable> {
    let b = a.binding(id)?;
    match b.kind {
        BindKind::Def => {
            let d = util::find_def(file, b.site)?;
            Some(def_callable(d, path, text))
        }
        BindKind::Assign => {
            let asg = util::find_assign(file, b.site)?;
            match asg.value.as_ref().map(Expr::unparen) {
                Some(Expr::Lambda(l)) if asg.targets.first().is_some_and(|t| t.as_ident().is_some()) => {
                    Some(UserCallable {
                        sig: from_params(&b.name, &l.params, None),
                        path: path.map(str::to_string),
                        range: l.range,
                        header: format!("{} = {}", b.name, lambda_header(&l.params)),
                        doc: None,
                        param_ranges: param_ranges(&l.params),
                    })
                }
                _ => None,
            }
        }
        BindKind::Load { load_ix, sym_ix } if depth < 4 => {
            let load = a.loads.get(load_ix as usize)?;
            let sym = load.symbols.get(sym_ix as usize)?;
            let (module, _, _) = load.module.as_ref()?;
            let target = xfile::loaded_file(w, module, path)?;
            let (other_path, parsed) = (target.0, target.1);
            let other = xfile::analysis_of(&other_path, &parsed);
            let oid = other.top_level(&sym.name)?;
            let (ref text2, ref p2) = *parsed;
            callable_of_binding(&p2.file, &other, oid, Some(&other_path), Some(text2), w, depth + 1)
        }
        _ => None,
    }
}

/// `def name(params)` and docstring of a `def`.
pub(crate) fn def_callable(d: &DefStmt, path: Option<&str>, text: Option<&str>) -> UserCallable {
    UserCallable {
        sig: from_params(&d.name.name, &d.params, docstring(d)),
        path: path.map(str::to_string),
        range: d.range,
        header: def_header(d, text),
        doc: docstring(d),
        param_ranges: param_ranges(&d.params),
    }
}

/// The docstring of a `def` (first statement is a string literal).
pub(crate) fn docstring(d: &DefStmt) -> Option<String> {
    match d.body.first() {
        Some(gd_starlark_syntax::ast::Stmt::Expr(e)) => match &e.expr {
            Expr::Str(s) => Some(dedent_doc(&s.value)),
            _ => None,
        },
        _ => None,
    }
}

fn dedent_doc(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let indent = lines
        .iter()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out: Vec<String> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if i == 0 {
            out.push(l.trim().to_string());
        } else {
            out.push(l.get(indent..).unwrap_or(l.trim_start()).trim_end().to_string());
        }
    }
    out.join("\n").trim().to_string()
}

/// `def name(a, b = 1, *args, **kwargs)`: the source header when the text is known, else rendered from the tree.
pub(crate) fn def_header(d: &DefStmt, text: Option<&str>) -> String {
    if let Some(t) = text {
        let end = d.colon.map_or(d.range.end, |c| c.start);
        let src = util::slice(t, TextRange::new(d.range.start, end.max(d.range.start)));
        if !src.is_empty() && src.len() < 2000 {
            return src.split_whitespace().collect::<Vec<_>>().join(" ").replace("( ", "(").replace(", )", ")");
        }
    }
    format!("def {}({})", d.name.name, params_text(&d.params))
}

fn lambda_header(params: &[Param]) -> String {
    format!("lambda {}", params_text(params))
}

/// Parameters rendered from the tree.
pub(crate) fn params_text(params: &[Param]) -> String {
    params.iter().map(param_label).collect::<Vec<_>>().join(", ")
}

/// One parameter as shown in signatures: `a`, `b = 1`, `*args`, `**kwargs`, `*`.
pub(crate) fn param_label(p: &Param) -> String {
    let name = p.name.as_ref().map_or("", |n| n.name.as_str());
    let mut s = match p.kind {
        ParamKind::Varargs => format!("*{name}"),
        ParamKind::Kwargs => format!("**{name}"),
        ParamKind::KwOnlyMarker => "*".to_string(),
        _ => name.to_string(),
    };
    if let Some(t) = &p.ty {
        s.push_str(": ");
        s.push_str(&util::render_expr(t, 60));
    }
    if let Some(d) = &p.default {
        s.push_str(" = ");
        s.push_str(&util::render_expr(d, 60));
    }
    s
}

/// What a call is validated against.
pub(crate) enum ValidationTarget<'w> {
    /// A builtin (also checked for the environment); its signature is built (and cached) by the caller.
    Builtin(&'w gd_builtins::Function),
    /// A user `def` / lambda.
    User(CallSignature),
}

/// HG `StarlarkGlobalFunctionInfoProvider.resolve` (top-level calls whose callee resolves to nothing, `glob`
/// always) then `StarlarkCallableFunctionInfoProvider`: what to validate a call against.
pub(crate) fn validation_target<'w>(
    p: &Parse,
    a: &Analysis,
    w: &'w dyn World,
    call: &CallExpr,
) -> Option<ValidationTarget<'w>> {
    let name = util::callee_name(call);
    let is_glob = name.as_deref() == Some("glob");
    if util::is_top_level_call(&p.file, call) && (is_glob || callee_binding(a, call).is_none()) {
        let b = w.builtins();
        let env = util::env_of(a.file_kind());
        if let Some(f) = name.as_deref().and_then(|n| b.get(n, env).or_else(|| b.get_any(n))) {
            return Some(ValidationTarget::Builtin(f));
        }
    }
    user_callable(p, a, w, call).map(|u| ValidationTarget::User(u.sig))
}

/// The callee for signature help / argument completion: a user callable when the callee resolves, else the builtin
/// of the file's environment (HG `BazelGlobalFunctions.by(call)`; any position).
pub(crate) fn help_target<'w>(p: &Parse, a: &Analysis, w: &'w dyn World, call: &CallExpr) -> Option<Callee<'w>> {
    if let Some(u) = user_callable(p, a, w, call) {
        return Some(Callee::User(u));
    }
    if callee_binding(a, call).is_some() {
        return None;
    }
    let name = util::callee_name(call)?;
    let b = w.builtins();
    if let Some(f) = b.get(&name, util::env_of(a.file_kind())) {
        return Some(Callee::Builtin(f));
    }
    // `native.cc_library(…)` in a macro: the BUILD-environment builtin (extension; HG has no `native.` lookup).
    let rest = name.strip_prefix("native.")?;
    b.get(rest, gd_builtins::Env::Build).map(Callee::Builtin)
}
