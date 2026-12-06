//! Diagnostics: syntax errors, annotators and inspections of docs/DESIGN.md §4.7.4 (ports of HG
//! `C/languages/starlark/{annotation,inspection}/*`; messages from `StarlarkBundle.properties`).

use crate::World;
use crate::calls;
use crate::codes;
use crate::messages as msg;
use crate::scope::{Analysis, BindKind, Binding, ScopeKind};
use crate::util::{self, file_name};
use crate::xfile::{self, LoadTarget};
use gd_core::{Diag, Edit, Fix, Severity, TextRange};
use gd_label::glob::GlobSpec;
use gd_starlark_syntax::ast::*;
use gd_starlark_syntax::lexer::TokenKind;
use gd_starlark_syntax::{FileKind, Parse};
use std::collections::{HashMap, HashSet};

const BUILD_NAMES: [&str; 2] = ["BUILD.bazel", "BUILD"];
const WORKSPACE_NAMES: [&str; 4] = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
const WORKSPACE_ONLY_NAMES: [&str; 3] = ["WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];

pub(crate) struct Cx<'a> {
    pub p: &'a Parse,
    pub a: &'a Analysis,
    pub w: &'a dyn World,
    pub kind: FileKind,
    pub name: &'a str,
    pub text: Option<&'a str>,
}

fn err(range: TextRange, code: &str, message: impl Into<String>) -> Diag {
    Diag::new(range, Severity::Error, code, message)
}

pub(crate) fn diagnostics(p: &Parse, a: &Analysis, w: &dyn World) -> Vec<Diag> {
    let cx = Cx { p, a, w, kind: a.file_kind(), name: file_name(w.file_path()), text: w.document_text() };
    let mut out = Vec::new();
    for e in &p.errors {
        out.push(err(e.range, codes::SYNTAX, e.message.clone()));
    }
    strings(&cx, &mut out);
    loads(&cx, &mut out);
    statements(&cx, &mut out);
    parameters(&cx, &mut out);
    call_validation(&cx, &mut out);
    unused(&cx, &mut out);
    globs(&cx, &mut out);
    undefined(&cx, &mut out);
    binding_conflicts(&cx, &mut out);
    assignments(&cx, &mut out);
    dict_keys(&cx, &mut out);
    python_syntax(&cx, &mut out);
    out.sort_by(|x, y| (x.range.start, x.range.end, &x.code).cmp(&(y.range.start, y.range.end, &y.code)));
    out.dedup();
    out
}

/// Source text of a range, or a rendering of `fallback`.
fn source(cx: &Cx<'_>, r: TextRange, fallback: impl FnOnce() -> String) -> String {
    match cx.text.map(|t| util::slice(t, r)) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => fallback(),
    }
}

// --- unterminated strings (HG StarlarkStringAnnotator) -------------------------------------------------------------

fn strings(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    let mut lits: Vec<&StrLit> = Vec::new();
    util::for_each_expr(&cx.p.file, &mut |e| {
        if let Expr::Str(s) | Expr::Bytes(s) = e {
            lits.push(s);
        }
    });
    util::for_each_stmt(&cx.p.file, |s, _| {
        if let Stmt::Load(l) = s {
            lits.extend(l.module.iter());
            lits.extend(l.symbols.iter().map(|x| &x.name));
        }
    });
    for s in lits {
        if s.terminated || s.range.is_empty() {
            continue;
        }
        let m = if s.triple {
            msg::MISSING_CLOSING_TRIPLE_QUOTE.to_string()
        } else {
            let q = cx
                .text
                .and_then(|t| t.get(..s.content_range.start as usize))
                .and_then(|t| t.chars().next_back())
                .filter(|c| *c == '"' || *c == '\'')
                .unwrap_or('"');
            msg::missing_closing_quote(q)
        };
        out.push(err(s.range, codes::UNTERMINATED_STRING, m));
    }
}

// --- loads ------------------------------------------------------------------------------------------------------

fn loads(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    // Placement (HG StarlarkLoadPlacementInspection).
    let config_file = WORKSPACE_NAMES.contains(&cx.name) || BUILD_NAMES.contains(&cx.name);
    let mut seen_other = false;
    for s in &cx.p.file.stmts {
        match s {
            Stmt::Load(l) => {
                if cx.kind == FileKind::Module {
                    out.push(err(l.range, codes::LOAD_PLACEMENT, msg::LOAD_NOT_ALLOWED_IN_MODULE));
                } else if !config_file && seen_other {
                    out.push(err(l.range, codes::LOAD_PLACEMENT, msg::LOAD_AFTER_STATEMENT));
                }
            }
            Stmt::Expr(e) if matches!(e.expr, Expr::Str(_)) => {}
            Stmt::Error(_) => {}
            _ => seen_other = true,
        }
    }
    util::for_each_stmt(&cx.p.file, |s, top| {
        if let Stmt::Load(l) = s
            && !top
        {
            let m =
                if cx.kind == FileKind::Module { msg::LOAD_NOT_ALLOWED_IN_MODULE } else { msg::LOAD_NOT_AT_TOP_LEVEL };
            out.push(err(l.range, codes::LOAD_PLACEMENT, m));
        }
    });

    for (li, l) in cx.a.loads.iter().enumerate() {
        // Parameters (HG StarlarkLoadParametersInspection).
        if l.module.is_none() {
            out.push(err(l.stmt, codes::LOAD_PARAMS, msg::LOAD_MISSING_FILENAME));
            continue;
        }
        if l.symbols.is_empty() {
            out.push(err(l.stmt, codes::LOAD_PARAMS, msg::LOAD_MISSING_SYMBOL));
        }
        let mut seen = HashSet::new();
        for (si, sym) in l.symbols.iter().enumerate() {
            if !seen.insert(sym.local.as_str()) {
                let range = if sym.named { sym.local_range } else { sym.name_range };
                let mut d = err(range, codes::LOAD_PARAMS, msg::LOAD_NAME_DEFINED_MORE_THAN_ONCE);
                d.fixes.push(Fix {
                    title: format!("Remove duplicate load symbol '{}'", sym.local),
                    edits: vec![remove_load_symbol(cx, li, si)],
                    preferred: true,
                });
                out.push(d);
            }
            // Private symbols (HG StarlarkLoadPrivateSymbolInspection).
            if sym.name.starts_with('_') {
                let range = if sym.named { sym.local_range.cover(sym.name_range) } else { sym.name_range };
                out.push(err(range, codes::LOAD_PRIVATE_SYMBOL, msg::LOAD_PRIVATE_SYMBOL));
            }
        }
        // Unresolved symbols (HG StarlarkLoadAnnotator): only when the loaded file resolves and parses.
        let Some((module, _, _)) = &l.module else { continue };
        if l.symbols.is_empty() {
            continue;
        }
        if let LoadTarget::Parsed(path, parsed) = xfile::load_target(cx.w, module, None) {
            let other = xfile::analysis_of(&path, &parsed);
            for sym in &l.symbols {
                if sym.name.is_empty() || other.top_level(&sym.name).is_some() {
                    continue;
                }
                let text = source(cx, sym.name_range, || format!("\"{}\"", sym.name));
                out.push(err(sym.name_range, codes::UNRESOLVED_LOAD_SYMBOL, msg::unresolved_reference(&text)));
            }
        }
    }
}

/// An edit removing one load symbol with its separator (the whole statement when it is the only symbol).
pub(crate) fn remove_load_symbol(cx: &Cx<'_>, load_ix: usize, sym_ix: usize) -> Edit {
    let Some(l) = cx.a.loads.get(load_ix) else { return Edit::default() };
    let items: Vec<TextRange> =
        l.symbols.iter().map(|s| if s.named { s.local_range.cover(s.name_range) } else { s.name_range }).collect();
    if items.len() <= 1 {
        return Edit { range: extend_to_line_end(cx.p, l.stmt), text: String::new() };
    }
    Edit { range: list_item_removal(&items, sym_ix), text: String::new() }
}

/// The range removing `items[i]` and one adjacent separator.
pub(crate) fn list_item_removal(items: &[TextRange], i: usize) -> TextRange {
    let Some(item) = items.get(i) else { return TextRange::default() };
    match (items.get(i + 1), i.checked_sub(1).and_then(|j| items.get(j))) {
        (Some(next), _) => TextRange::new(item.start, next.start),
        (None, Some(prev)) => TextRange::new(prev.end, item.end),
        (None, None) => *item,
    }
}

/// Extends a statement range over the rest of its line (trailing whitespace/comment and the line break).
fn extend_to_line_end(p: &Parse, r: TextRange) -> TextRange {
    let mut end = r.end;
    let i = p.tokens.partition_point(|t| t.range.start < r.end);
    for t in p.tokens.get(i..).unwrap_or_default() {
        match t.kind {
            TokenKind::Whitespace | TokenKind::Comment | TokenKind::Semicolon => end = t.range.end,
            TokenKind::Newline => {
                end = t.range.end;
                break;
            }
            _ => break,
        }
    }
    TextRange::new(r.start, end)
}

// --- statements -------------------------------------------------------------------------------------------------

fn statements(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    let def_message = if cx.name == "MODULE.bazel" {
        Some(msg::FUNCTION_DECLARATION_IN_MODULE)
    } else if BUILD_NAMES.contains(&cx.name) {
        Some(msg::FUNCTION_DECLARATION_IN_BUILD)
    } else if WORKSPACE_NAMES.contains(&cx.name) {
        Some(msg::FUNCTION_DECLARATION_IN_WORKSPACE)
    } else {
        None
    };
    for s in &cx.p.file.stmts {
        match s {
            Stmt::For(f) => {
                let m = if BUILD_NAMES.contains(&cx.name) {
                    msg::FOR_PLACEMENT_BUILD
                } else if WORKSPACE_ONLY_NAMES.contains(&cx.name) {
                    msg::FOR_PLACEMENT_WORKSPACE
                } else {
                    msg::FOR_PLACEMENT
                };
                out.push(err(f.range, codes::STATEMENT_PLACEMENT, m));
            }
            Stmt::If(i) => {
                let m = if BUILD_NAMES.contains(&cx.name) {
                    msg::IF_PLACEMENT_BUILD
                } else if WORKSPACE_ONLY_NAMES.contains(&cx.name) {
                    msg::IF_PLACEMENT_WORKSPACE
                } else {
                    msg::IF_PLACEMENT
                };
                out.push(err(i.range, codes::STATEMENT_PLACEMENT, m));
            }
            _ => {}
        }
    }
    // Control flow (HG StarlarkControlFlowContextInspection): `break`/`continue` need an enclosing `for` (any
    // ancestor, as in HG), `return` an enclosing `def`.
    fn walk(stmts: &[Stmt], in_for: bool, in_def: bool, def_msg: Option<&str>, out: &mut Vec<Diag>, depth: u32) {
        if depth > 400 {
            return;
        }
        for s in stmts {
            match s {
                Stmt::Break(r) if !in_for => out.push(err(*r, codes::CONTROL_FLOW, msg::BREAK_OUTSIDE_FOR)),
                Stmt::Continue(r) if !in_for => out.push(err(*r, codes::CONTROL_FLOW, msg::CONTINUE_OUTSIDE_FOR)),
                Stmt::Return(r) if !in_def => out.push(err(r.range, codes::CONTROL_FLOW, msg::RETURN_OUTSIDE_FUNCTION)),
                Stmt::Def(d) => {
                    if let Some(m) = def_msg {
                        out.push(err(d.range, codes::DEF_IN_BUILD, m));
                    }
                    walk(&d.body, in_for, true, def_msg, out, depth + 1);
                }
                Stmt::For(f) => walk(&f.body, true, in_def, def_msg, out, depth + 1),
                Stmt::If(i) => {
                    walk(&i.then, in_for, in_def, def_msg, out, depth + 1);
                    for (_, b) in &i.elifs {
                        walk(b, in_for, in_def, def_msg, out, depth + 1);
                    }
                    if let Some(b) = &i.else_ {
                        walk(b, in_for, in_def, def_msg, out, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }
    walk(&cx.p.file.stmts, false, false, def_message, out, 0);
}

// --- parameters (HG StarlarkFunctionParameterValidationInspection) ----------------------------------------------

#[derive(PartialEq, Eq, Clone, Copy)]
enum PState {
    BeforeOptional,
    AfterOptional,
    AfterVariadic,
    AfterKeywordVariadic,
}

fn parameters(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    let mut lists: Vec<&[Param]> = Vec::new();
    util::for_each_stmt(&cx.p.file, |s, _| {
        if let Stmt::Def(d) = s {
            lists.push(&d.params);
        }
    });
    util::for_each_expr(&cx.p.file, &mut |e| {
        if let Expr::Lambda(l) = e {
            lists.push(&l.params);
        }
    });
    for params in lists {
        validate_params(params, out);
    }
}

fn validate_params(params: &[Param], out: &mut Vec<Diag>) {
    let d = |r: TextRange, m: String| err(r, codes::PARAM_VALIDATION, m);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut state = PState::BeforeOptional;
    let mut boundary_seen = false;
    for (i, p) in params.iter().enumerate() {
        if state == PState::AfterKeywordVariadic {
            out.push(d(p.range, msg::PARAMETERS_AFTER_KEYWORD_VARIADIC.to_string()));
            continue;
        }
        if p.kind == ParamKind::KwOnlyMarker {
            if boundary_seen || state == PState::AfterVariadic {
                out.push(d(p.range, msg::PARAMETERS_MULTIPLE_VARIADIC.to_string()));
                continue;
            }
            boundary_seen = true;
            state = PState::AfterVariadic;
            let valid = params.get(i + 1).is_some_and(|n| matches!(n.kind, ParamKind::Mandatory | ParamKind::Optional));
            if !valid {
                out.push(d(p.range, msg::PARAMETERS_BARE_ASTERISK.to_string()));
            }
            continue;
        }
        if let Some(n) = p.name.as_ref().filter(|n| !n.name.is_empty())
            && !seen.insert(n.name.as_str())
        {
            out.push(d(p.range, msg::parameters_duplicate_name(&n.name)));
        }
        match p.kind {
            ParamKind::Mandatory if state == PState::AfterOptional => {
                out.push(d(p.range, msg::PARAMETERS_MANDATORY_AFTER_OPTIONAL.to_string()));
            }
            ParamKind::Optional if state == PState::BeforeOptional => state = PState::AfterOptional,
            ParamKind::Varargs => {
                if state == PState::AfterVariadic {
                    out.push(d(p.range, msg::PARAMETERS_MULTIPLE_VARIADIC.to_string()));
                } else {
                    state = PState::AfterVariadic;
                }
            }
            ParamKind::Kwargs => state = PState::AfterKeywordVariadic,
            _ => {}
        }
    }
}

// --- call validation (HG StarlarkFunctionCallValidationInspection) ----------------------------------------------

fn call_validation(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    let calls = util::all_calls(&cx.p.file);
    let env = util::call_env_of(cx.name);
    // One signature per builtin per pass (keyed by the builtin's address: `get` and `get_any` may answer different
    // functions of the same name).
    let mut builtin_sigs: HashMap<usize, crate::CallSignature> = HashMap::new();
    for call in calls {
        out.extend(calls::validate_order(call));
        let name = util::callee_name(call);
        let is_override = matches!(name.as_deref(), Some("git_override" | "archive_override"));
        if is_override && has_matching_bazel_dep(&cx.p.file, call) {
            // HG: the callee resolves to the `bazel_dep` call, so neither provider yields a signature.
            continue;
        }
        let Some(target) = calls::validation_target(cx.p, cx.a, cx.w, call) else { continue };
        let (user_sig, builtin) = match target {
            calls::ValidationTarget::Builtin(f) => (None, Some(f)),
            calls::ValidationTarget::User(sig) => (Some(sig), None),
        };
        if let Some(f) = builtin
            && let Some(env) = env
            && !f.env.contains(env)
        {
            let mut allowed: Vec<&str> = f.env.iter().map(|e| e.as_str()).collect();
            allowed.sort_unstable();
            let callee = name.clone().unwrap_or_else(|| "<call>".to_string());
            let m = msg::call_not_available_in_environment(&callee, env.as_str(), &allowed.join(", "));
            out.push(err(call.callee.range(), codes::CALL_VALIDATION, m));
            continue;
        }
        let sig = match (&user_sig, builtin) {
            (Some(sig), _) => sig,
            (None, Some(f)) => {
                builtin_sigs.entry(std::ptr::from_ref(f) as usize).or_insert_with(|| calls::params_of_builtin(f))
            }
            (None, None) => continue,
        };
        for mut d in calls::validate_against(sig, call) {
            if d.message.starts_with("Cannot find a parameter with name") {
                add_remove_argument_fix(cx, call, d.range, &mut d);
            }
            out.push(d);
        }
        if is_override {
            out.push(err(call.callee.range(), codes::CALL_VALIDATION, msg::CALL_OVERRIDE_MISSING_DEP));
        }
    }
}

fn add_remove_argument_fix(_cx: &Cx<'_>, call: &CallExpr, name_range: TextRange, d: &mut Diag) {
    let items: Vec<TextRange> = call.args.iter().map(Arg::range).collect();
    let Some(i) = items.iter().position(|r| r.contains_range(name_range)) else { return };
    let range = if items.len() == 1 {
        match (call.rparen, items.first()) {
            (Some(rp), Some(item)) => TextRange::new(item.start, rp.start),
            _ => list_item_removal(&items, i),
        }
    } else {
        list_item_removal(&items, i)
    };
    d.fixes.push(Fix {
        title: "Remove argument".to_string(),
        edits: vec![Edit { range, text: String::new() }],
        preferred: false,
    });
}

/// `archive_override` / `git_override(module_name = "m")` with a `bazel_dep(name = "m")` call in the file (HG
/// `StarlarkFunctionCallReference`).
pub(crate) fn has_matching_bazel_dep(f: &File, call: &CallExpr) -> bool {
    matching_bazel_dep(f, call).is_some()
}

/// The `bazel_dep(name = <module_name>)` call an override refers to.
pub(crate) fn matching_bazel_dep<'a>(f: &'a File, call: &CallExpr) -> Option<&'a CallExpr> {
    let module = gd_starlark_syntax::query::named_arg(call, "module_name").and_then(Expr::as_str)?;
    util::all_calls(f).into_iter().find(|c| {
        util::callee_name(c).as_deref() == Some("bazel_dep")
            && gd_starlark_syntax::query::named_arg(c, "name")
                .and_then(Expr::as_str)
                .is_some_and(|n| n.value == module.value)
    })
}

// --- unused declarations (HG StarlarkDeclarationAnnotator) ------------------------------------------------------

fn kind_label(b: &Binding) -> &'static str {
    match b.kind {
        BindKind::Def => "Function",
        BindKind::Param(_) => "Parameter",
        BindKind::Load { .. } => "Load value",
        BindKind::TypeAlias => "Type alias",
        BindKind::TypeParam => "Type parameter",
        BindKind::Assign | BindKind::TypeDecl | BindKind::For | BindKind::Comp => "Variable",
    }
}

fn is_ref_kind(b: &Binding) -> bool {
    matches!(b.kind, BindKind::Assign | BindKind::TypeDecl | BindKind::For | BindKind::Comp)
}

/// Per-binding reference facts (computed once per file).
struct RefFacts {
    /// Number of reads resolving to the binding.
    reads: Vec<u32>,
    /// Bindings some other binding re-binds (`first`).
    rebound: HashSet<u32>,
}

impl RefFacts {
    fn new(a: &Analysis) -> RefFacts {
        let mut reads = vec![0u32; a.bindings.len()];
        for r in &a.refs {
            if r.own.is_none()
                && let Some(c) = r.target.and_then(|t| reads.get_mut(t as usize))
            {
                *c += 1;
            }
        }
        let rebound = a.bindings.iter().filter_map(|b| b.first).collect();
        RefFacts { reads, rebound }
    }
}

/// HG `isUnreferenced`.
fn unreferenced(cx: &Cx<'_>, facts: &RefFacts, id: u32) -> bool {
    let Some(b) = cx.a.binding(id) else { return false };
    let top = match b.kind {
        BindKind::Assign | BindKind::TypeDecl | BindKind::Def | BindKind::TypeAlias => b.top_level,
        _ => false,
    };
    if !top && b.name.starts_with('_') {
        return false;
    }
    // Type aliases are file-local unless typed Starlark makes them values (not supported: never "loaded").
    if top
        && !b.name.starts_with('_')
        && b.kind != BindKind::TypeAlias
        && cx.kind == FileKind::Extension
        && cx.w.is_loaded_elsewhere(&b.name)
    {
        return false;
    }
    if facts.reads.get(id as usize).is_some_and(|&n| n > 0) {
        return false;
    }
    if !is_ref_kind(b) {
        // Any reference counts, also a re-binding occurrence that resolves to it.
        return !facts.rebound.contains(&id);
    }
    true
}

fn unused(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    let facts = RefFacts::new(cx.a);
    for (i, b) in cx.a.bindings.iter().enumerate() {
        let id = crate::scope::ix(i);
        if b.name == "_" || b.name.is_empty() {
            continue;
        }
        if matches!(b.kind, BindKind::Param(ParamKind::Varargs | ParamKind::Kwargs)) {
            continue;
        }
        let is_unused = if !is_ref_kind(b) || !b.in_binding_stmt() {
            unreferenced(cx, &facts, id)
        } else {
            match b.first {
                Some(orig) => unreferenced(cx, &facts, orig),
                None => unreferenced(cx, &facts, id),
            }
        };
        if !is_unused {
            continue;
        }
        let mut d = Diag::new(
            b.range,
            Severity::Hint,
            codes::UNUSED_DECLARATION,
            msg::unused_declaration(kind_label(b), &b.name),
        );
        d.unnecessary = true;
        if let BindKind::Load { load_ix, sym_ix } = b.kind {
            d.fixes.push(Fix {
                title: format!("Remove unused load symbol '{}'", b.name),
                edits: vec![remove_load_symbol(cx, load_ix as usize, sym_ix as usize)],
                preferred: true,
            });
        }
        out.push(d);
    }
}

// --- glob (HG StarlarkGlobAnnotator) ----------------------------------------------------------------------------

/// The literal include patterns of a `glob` call (`None` when the include argument is not a list literal).
pub(crate) fn glob_spec(call: &CallExpr) -> Option<(GlobSpec, Vec<&StrLit>)> {
    let include = gd_starlark_syntax::query::named_arg(call, "include")
        .or_else(|| call.args.first().and_then(|a| if let Arg::Positional(e) = a { Some(e) } else { None }));
    fn literal_list(e: &Expr) -> Option<Vec<&StrLit>> {
        match e.unparen() {
            Expr::List(l) => Some(l.elems.iter().filter_map(|x| x.unparen().as_str()).collect()),
            _ => None,
        }
    }
    let includes = match include {
        Some(e) => literal_list(e)?,
        None => Vec::new(),
    };
    let excludes = gd_starlark_syntax::query::named_arg(call, "exclude").and_then(literal_list).unwrap_or_default();
    let exclude_directories = !matches!(
        gd_starlark_syntax::query::named_arg(call, "exclude_directories"),
        Some(Expr::Int(l)) if l.text == "0"
    );
    let allow_empty = match gd_starlark_syntax::query::named_arg(call, "allow_empty") {
        Some(Expr::Bool(l)) => Some(l.text == "True"),
        _ => None,
    };
    let spec = GlobSpec {
        include: includes.iter().map(|s| s.value.clone()).collect(),
        exclude: excludes.iter().map(|s| s.value.clone()).collect(),
        exclude_directories,
        allow_empty,
    };
    Some((spec, includes))
}

fn globs(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    // Deviation: BUILD files only (HG evaluates globs of `.bzl` macros against the `.bzl` directory).
    if cx.kind != FileKind::Build {
        return;
    }
    let dir = util::dir_of(cx.w.file_path());
    for call in util::all_calls(&cx.p.file) {
        if !matches!(call.callee.as_ref(), Expr::Ident(i) if i.name == "glob") {
            continue;
        }
        let Some((spec, includes)) = glob_spec(call) else { continue };
        let allowed = spec
            .allow_empty
            .unwrap_or_else(|| gd_label::glob::default_allow_empty(cx.w.bazel_version(), cx.w.disallow_empty_glob()));
        if allowed {
            continue;
        }
        let fix = Fix {
            title: msg::QUICKFIX_GLOB_ALLOW_EMPTY.to_string(),
            edits: vec![allow_empty_edit(cx.p, call)],
            preferred: true,
        };
        if let Some(files) = cx.w.glob(dir, &spec)
            && files.is_empty()
        {
            let mut d = err(call.callee.range(), codes::GLOB_EMPTY, msg::GLOB_EMPTY);
            d.fixes.push(fix.clone());
            out.push(d);
        }
        for lit in includes {
            if gd_label::glob::validate_pattern(&lit.value).is_some() {
                continue;
            }
            let one = GlobSpec {
                include: vec![lit.value.clone()],
                exclude: Vec::new(),
                exclude_directories: true,
                allow_empty: None,
            };
            if let Some(files) = cx.w.glob(dir, &one)
                && files.is_empty()
            {
                let mut d = Diag::new(lit.range, Severity::Warning, codes::GLOB_EMPTY, msg::GLOB_EMPTY_PATTERN);
                d.fixes.push(fix.clone());
                out.push(d);
            }
        }
    }
}

/// HG `StarlarkGlobAllowEmptyQuickFix`: replace an existing `allow_empty` argument, else append one.
pub(crate) fn allow_empty_edit(p: &Parse, call: &CallExpr) -> Edit {
    const ARG: &str = "allow_empty = True";
    if let Some(Arg::Named { range, .. }) = call.args.iter().find(|a| a.name().is_some_and(|n| n.name == "allow_empty"))
    {
        return Edit { range: *range, text: ARG.to_string() };
    }
    match call.args.last() {
        Some(last) => {
            let end = last.range().end;
            let limit = call.rparen.map_or(call.range.end, |r| r.start);
            let i = p.tokens.partition_point(|t| t.range.start < end);
            let comma = p
                .tokens
                .get(i..)
                .unwrap_or_default()
                .iter()
                .take_while(|t| t.range.start < limit)
                .find(|t| !t.kind.is_trivia() && t.kind != TokenKind::Newline);
            match comma {
                Some(t) if t.kind == TokenKind::Comma => {
                    Edit { range: TextRange::empty(t.range.end), text: format!(" {ARG}") }
                }
                _ => Edit { range: TextRange::empty(end), text: format!(", {ARG}") },
            }
        }
        None => Edit { range: TextRange::empty(call.lparen.end), text: ARG.to_string() },
    }
}

// --- undefined variables (HG StarlarkVariableUsageInspection, "not defined" part) --------------------------------

fn undefined(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    if !util::builtins_known(cx.w) {
        return;
    }
    let b = cx.w.builtins();
    let mut reported = HashSet::new();
    for r in &cx.a.refs {
        if r.own.is_some() || r.target.is_some() || r.in_type || r.dot_object || r.name == "_" {
            continue;
        }
        if b.is_known_global(&r.name) || EXTRA_GLOBALS.contains(&r.name.as_str()) {
            continue;
        }
        if bound_anywhere(cx.a, &r.name, r.scope) {
            continue;
        }
        if reported.insert(r.range) {
            out.push(err(r.range, codes::UNDEFINED_VARIABLE, msg::variable_undefined(&r.name)));
        }
    }
}

/// Starlark universe names and WORKSPACE-only natives that the signature data may lack.
const EXTRA_GLOBALS: &[&str] = &[
    "abs",
    "all",
    "any",
    "bool",
    "dict",
    "dir",
    "enumerate",
    "fail",
    "float",
    "getattr",
    "hasattr",
    "hash",
    "int",
    "len",
    "list",
    "max",
    "min",
    "print",
    "range",
    "repr",
    "reversed",
    "sorted",
    "str",
    "tuple",
    "type",
    "zip",
    // WORKSPACE natives (no WORKSPACE environment in the data).
    "android_ndk_repository",
    "android_sdk_repository",
    "bind",
    "local_repository",
    "new_local_repository",
    "workspace",
];

/// HG scope index: the name has a (value) binding in an enclosing function or file scope, at any position.
fn bound_anywhere(a: &Analysis, name: &str, scope: u32) -> bool {
    let mut cur = Some(scope);
    let mut guard = 0;
    while let Some(si) = cur {
        guard += 1;
        if guard > a.scopes.len() + 1 {
            break;
        }
        let Some(s) = a.scope(si) else { break };
        if s.kind != ScopeKind::Comp
            && s.by_name.get(name).is_some_and(|ids| ids.iter().any(|&id| a.binding(id).is_some_and(Binding::is_value)))
        {
            return true;
        }
        cur = s.parent;
    }
    false
}

// --- binding conflicts (HG StarlarkBindingConflictInspection) ---------------------------------------------------

fn binding_conflicts(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    if BUILD_NAMES.contains(&cx.name) || WORKSPACE_ONLY_NAMES.contains(&cx.name) {
        return;
    }
    #[derive(PartialEq, Clone, Copy)]
    enum Sc {
        Global,
        FileLocal,
    }
    let mut decls: HashMap<String, Vec<(TextRange, Sc)>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut add = |name: &str, r: TextRange, s: Sc| {
        if name.is_empty() {
            return;
        }
        let e = decls.entry(name.to_string()).or_default();
        if e.is_empty() {
            order.push(name.to_string());
        }
        e.push((r, s));
    };
    for s in &cx.p.file.stmts {
        match s {
            Stmt::Def(d) => add(&d.name.name, d.name.range, Sc::Global),
            Stmt::Assign(a) => {
                if let Some(Expr::Ident(i)) = a.targets.first()
                    && i.name != "_"
                {
                    add(&i.name, a.range, Sc::Global);
                }
            }
            Stmt::TypeDecl(t) => add(&t.name.name, t.range, Sc::Global),
            Stmt::Load(l) => {
                for sym in &l.symbols {
                    match &sym.local {
                        Some(alias) => add(&alias.name, alias.range.cover(sym.name.range), Sc::FileLocal),
                        None => add(&sym.name.value, sym.name.range, Sc::FileLocal),
                    }
                }
            }
            _ => {}
        }
    }
    for name in order {
        let Some(list) = decls.get(&name) else { continue };
        if list.len() <= 1 {
            continue;
        }
        let cross = list.iter().any(|(_, s)| *s == Sc::Global) && list.iter().any(|(_, s)| *s == Sc::FileLocal);
        let (mut seen_global, mut seen_local) = (false, false);
        for (r, s) in list {
            let first = !seen_global && !seen_local;
            let same = if *s == Sc::Global { seen_global } else { seen_local };
            let m = if first && !cross {
                msg::BINDING_CONFLICT_ORIGINAL.to_string()
            } else if same {
                msg::binding_conflict_same_kind(&name)
            } else {
                msg::binding_conflict_cross_kind(&name, if *s == Sc::Global { "global" } else { "file-local" })
            };
            out.push(err(*r, codes::BINDING_CONFLICT, m));
            if *s == Sc::Global {
                seen_global = true;
            } else {
                seen_local = true;
            }
        }
    }
}

// --- assignments (HG StarlarkInvalidAssignmentTargetInspection, StarlarkAssignmentArityMismatchInspection) -------

fn assignments(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    util::for_each_stmt(&cx.p.file, |s, _| match s {
        Stmt::Assign(a) => {
            if let Some(t) = a.targets.first() {
                invalid_target(cx, t, out);
                if let Some(v) = &a.value {
                    arity(t, v, out);
                }
            }
        }
        Stmt::AugAssign(a) => {
            if matches!(a.target.unparen(), Expr::Tuple(_) | Expr::List(_)) {
                out.push(err(
                    a.target.range(),
                    codes::INVALID_ASSIGNMENT_TARGET,
                    msg::ASSIGNMENT_TARGET_AUGMENTED_SEQUENCE,
                ));
            } else {
                invalid_target(cx, &a.target, out);
            }
        }
        Stmt::For(f) => {
            if let Some(t) = &f.target {
                invalid_target(cx, t, out);
                if let Some(it) = &f.iter {
                    iteration_arity(t, it, out);
                }
            }
        }
        _ => {}
    });
    util::for_each_expr(&cx.p.file, &mut |e| {
        if let Expr::ListComp(c) | Expr::DictComp(c) = e {
            for cl in &c.clauses {
                if let CompClause::For { target: Some(t), iter: Some(it), .. } = cl {
                    iteration_arity(t, it, out);
                }
            }
        }
    });
}

fn invalid_target(cx: &Cx<'_>, t: &Expr, out: &mut Vec<Diag>) {
    if let Some(bad) = first_invalid_target(t) {
        let text = source(cx, bad.range(), || util::render_expr(bad, 80));
        out.push(err(bad.range(), codes::INVALID_ASSIGNMENT_TARGET, msg::assignment_target_invalid(&text)));
    }
}

fn first_invalid_target(t: &Expr) -> Option<&Expr> {
    match t {
        Expr::Ident(_) | Expr::Dot(_) | Expr::Index(_) | Expr::Error(_) => None,
        Expr::Paren(inner, _) => first_invalid_target(inner),
        Expr::Tuple(TupleExpr { elems, .. }) | Expr::List(ListExpr { elems, .. }) => {
            elems.iter().find_map(|e| match e {
                Expr::Star(s) => s.expr.as_deref().and_then(first_invalid_target),
                other => first_invalid_target(other),
            })
        }
        other => Some(other),
    }
}

fn destructuring_targets(e: &Expr) -> Option<&[Expr]> {
    match e {
        Expr::Paren(inner, _) => destructuring_targets(inner),
        Expr::Tuple(t) => Some(&t.elems),
        Expr::List(l) => Some(&l.elems),
        _ => None,
    }
}

/// Elements of a value for arity checks; `Dict` yields its keys (owned list of references).
fn destructuring_elements(e: &Expr) -> Option<Vec<&Expr>> {
    match e {
        Expr::Paren(inner, _) => destructuring_elements(inner),
        Expr::Tuple(t) => Some(t.elems.iter().collect()),
        Expr::List(l) => Some(l.elems.iter().collect()),
        Expr::Dict(d) => Some(d.entries.iter().map(|en| &en.key).collect()),
        Expr::Bool(_) | Expr::Float(_) | Expr::Int(_) | Expr::None_(_) | Expr::Str(_) => Some(vec![e]),
        _ => None,
    }
}

fn arity(left: &Expr, right: &Expr, out: &mut Vec<Diag>) -> bool {
    let Some(l) = destructuring_targets(left) else { return true };
    let Some(r) = destructuring_elements(right) else { return true };
    if l.len() != r.len() {
        out.push(err(left.range(), codes::ASSIGNMENT_ARITY, msg::assignment_arity_mismatch(l.len(), r.len())));
        return false;
    }
    let mut ok = true;
    for (x, y) in l.iter().zip(r) {
        if !arity(x, y, out) {
            ok = false;
        }
    }
    ok
}

fn iteration_arity(left: &Expr, iterable: &Expr, out: &mut Vec<Diag>) {
    let Some(values) = destructuring_elements(iterable) else { return };
    for v in values {
        arity(left, v, out);
    }
}

// --- dict keys (HG StarlarkInvalidDictKeyInspection) -------------------------------------------------------------

/// A statically known dict key in canonical form: floats with an exact integer value are stored as `Int` (Starlark
/// `1 == 1.0`), other floats by their bits (`-0.0` is canonicalised to `Int(0)`; literals are never NaN), so equal
/// keys hash equally and duplicate detection is O(entries) (generated `.bzl` dicts can have 10⁴+ entries).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Str(Vec<u8>),
    Int(i128),
    Float(u64),
    Bool(bool),
    None_,
    Tuple(Vec<Key>),
}

impl Key {
    fn float(f: f64) -> Key {
        match exact_int(f) {
            Some(i) => Key::Int(i),
            None => Key::Float(f.to_bits()),
        }
    }
}

fn exact_int(f: f64) -> Option<i128> {
    if !f.is_finite() || f.fract() != 0.0 || f.abs() > 1e30 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(f as i128)
}

fn parse_int(text: &str) -> Option<i128> {
    let t = text.to_ascii_lowercase();
    if let Some(h) = t.strip_prefix("0x") {
        i128::from_str_radix(h, 16).ok()
    } else if let Some(o) = t.strip_prefix("0o") {
        i128::from_str_radix(o, 8).ok()
    } else {
        t.parse().ok()
    }
}

/// HG `StarlarkStringDecoder.decodeContent`: the bytes Bazel's lexer assigns to a string literal (octal escapes
/// are bytes; unknown escapes keep the backslash).
fn decode_bytes(content: &str, raw: bool, triple: bool, quote: char) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chars = content.chars().peekable();
    let push_char = |out: &mut Vec<u8>, c: char| {
        let mut buf = [0u8; 4];
        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    };
    while let Some(c) = chars.next() {
        match c {
            '\n' if !triple => return out,
            '\\' => {
                let Some(&n) = chars.peek() else { return out };
                if raw {
                    out.push(b'\\');
                    if n == '\r' {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        out.push(b'\n');
                    } else if n == '\n' {
                        chars.next();
                        out.push(b'\n');
                    } else {
                        chars.next();
                        push_char(&mut out, n);
                    }
                    continue;
                }
                chars.next();
                match n {
                    '\r' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    '\n' => {}
                    'a' => out.push(0x07),
                    'b' => out.push(0x08),
                    'f' => out.push(0x0C),
                    'n' => out.push(b'\n'),
                    'r' => out.push(b'\r'),
                    't' => out.push(b'\t'),
                    'v' => out.push(0x0B),
                    '\\' | '\'' | '"' => push_char(&mut out, n),
                    '0'..='7' => {
                        let mut v = n.to_digit(8).unwrap_or(0);
                        for _ in 0..2 {
                            match chars.peek().and_then(|d| d.to_digit(8)) {
                                Some(d) => {
                                    v = (v << 3) | d;
                                    chars.next();
                                }
                                None => break,
                            }
                        }
                        out.push((v & 0xff) as u8);
                    }
                    other => {
                        out.push(b'\\');
                        push_char(&mut out, other);
                    }
                }
            }
            c if (c == '\'' || c == '"') && !triple && c == quote => return out,
            c => push_char(&mut out, c),
        }
    }
    out
}

fn static_key(e: &Expr, text: Option<&str>) -> Option<Key> {
    match e.unparen() {
        Expr::Str(s) => {
            let raw_content = text.map(|t| util::slice(t, s.content_range));
            let quote = text
                .and_then(|t| t.get(..s.content_range.start as usize))
                .and_then(|t| t.chars().next_back())
                .unwrap_or('"');
            Some(Key::Str(match raw_content {
                Some(c) if !c.is_empty() || s.value.is_empty() => decode_bytes(c, s.raw, s.triple, quote),
                _ => s.value.as_bytes().to_vec(),
            }))
        }
        Expr::Int(l) => parse_int(&l.text).map(Key::Int),
        Expr::Float(l) => l.text.to_ascii_lowercase().parse::<f64>().ok().map(Key::float),
        Expr::Bool(l) => Some(Key::Bool(l.text == "True")),
        Expr::None_(_) => Some(Key::None_),
        Expr::Unary(u) if matches!(u.op, UnaryOp::Neg | UnaryOp::Pos) => {
            let k = static_key(u.operand.as_deref()?, text)?;
            let neg = u.op == UnaryOp::Neg;
            match k {
                Key::Int(i) => Some(Key::Int(if neg { i.checked_neg()? } else { i })),
                Key::Float(bits) => {
                    let f = f64::from_bits(bits);
                    Some(Key::float(if neg { -f } else { f }))
                }
                _ => None,
            }
        }
        Expr::Tuple(t) => t.elems.iter().map(|x| static_key(x, text)).collect::<Option<Vec<_>>>().map(Key::Tuple),
        _ => None,
    }
}

fn unhashable(e: &Expr) -> bool {
    match e.unparen() {
        Expr::List(_) | Expr::Dict(_) => true,
        Expr::Tuple(t) => t.elems.iter().any(unhashable),
        _ => false,
    }
}

fn dict_keys(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    util::for_each_expr(&cx.p.file, &mut |e| match e {
        Expr::Dict(d) => {
            let mut seen: HashSet<Key> = HashSet::new();
            for en in d.entries.iter().filter(|en| !en.double_star) {
                if unhashable(&en.key) {
                    out.push(err(en.key.range(), codes::DICT_KEY, msg::DICT_KEY_NOT_HASHABLE));
                }
                let Some(k) = static_key(&en.key, cx.text) else { continue };
                if !seen.insert(k) {
                    out.push(err(en.key.range(), codes::DICT_KEY, msg::DICT_KEY_DUPLICATE));
                }
            }
        }
        Expr::DictComp(c) => {
            if let Some(k) = c.element.as_deref()
                && unhashable(k)
            {
                out.push(err(k.range(), codes::DICT_KEY, msg::DICT_KEY_NOT_HASHABLE));
            }
        }
        _ => {}
    });
}

// --- unsupported Python syntax (HG StarlarkUnsupportedPythonSyntaxInspection) ------------------------------------

fn is_comparison(op: BinOp) -> bool {
    matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Eq | BinOp::Le | BinOp::Ge | BinOp::NotEq | BinOp::In | BinOp::NotIn)
}

fn python_syntax(cx: &Cx<'_>, out: &mut Vec<Diag>) {
    for t in &cx.p.tokens {
        if let TokenKind::ReservedKeyword(k) = t.kind {
            out.push(err(t.range, codes::RESERVED_KEYWORD, msg::unsupported_keyword(k.as_str())));
        }
    }
    let u = codes::UNSUPPORTED_PYTHON_SYNTAX;
    // Star expressions inside type annotations are type syntax, not unpacking.
    let mut type_ranges: Vec<TextRange> = Vec::new();
    util::for_each_stmt(&cx.p.file, |s, _| match s {
        Stmt::Assign(a) => type_ranges.extend(a.ty.iter().map(Expr::range)),
        Stmt::AugAssign(a) => type_ranges.extend(a.ty.iter().map(Expr::range)),
        Stmt::TypeDecl(t) => type_ranges.push(t.ty.range()),
        Stmt::TypeAlias(t) => type_ranges.extend(t.value.iter().map(Expr::range)),
        Stmt::Def(d) => {
            type_ranges.extend(d.ret.iter().map(Expr::range));
            type_ranges.extend(d.params.iter().filter_map(|p| p.ty.as_ref()).map(Expr::range));
        }
        _ => {}
    });
    util::for_each_expr(&cx.p.file, &mut |e| match e {
        Expr::Generator(c) => out.push(err(c.range, u, msg::UNSUPPORTED_GENERATOR_EXPRESSION)),
        Expr::Star(s) if !type_ranges.iter().any(|r| r.contains_range(s.range)) => {
            out.push(err(s.range, u, msg::UNSUPPORTED_UNPACKING_EXPRESSION));
        }
        Expr::Dict(d) => {
            for en in d.entries.iter().filter(|en| en.double_star) {
                out.push(err(en.range, u, msg::UNSUPPORTED_UNPACKING_EXPRESSION));
            }
        }
        Expr::Binary(b) => {
            if b.op == BinOp::Pow {
                out.push(err(b.op_range, u, msg::unsupported_binary_operator(b.op.as_str())));
            } else if is_comparison(b.op) {
                let cmp = |x: Option<&Expr>| matches!(x, Some(Expr::Binary(o)) if is_comparison(o.op));
                if cmp(Some(&b.lhs)) || cmp(b.rhs.as_deref()) {
                    out.push(err(b.op_range, u, msg::UNSUPPORTED_CHAINED_COMPARISON));
                }
            }
        }
        _ => {}
    });
}
