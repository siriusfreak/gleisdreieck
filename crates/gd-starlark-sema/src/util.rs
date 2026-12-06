//! Small shared helpers: environments, AST lookups by range, position contexts, rendering.

use gd_builtins::Env;
use gd_core::{TextRange, paths};
use gd_starlark_syntax::ast::*;
use gd_starlark_syntax::query::{self, NodeRef};
use gd_starlark_syntax::{FileKind, Parse};

/// HG `Environment.from` (completion, builtin lookup): BUILD → Build, MODULE/WORKSPACE → Module, REPO → Repo,
/// VENDOR → Vendor, everything else → Bzl.
pub(crate) fn env_of(kind: FileKind) -> Env {
    match kind {
        FileKind::Build => Env::Build,
        FileKind::Module | FileKind::Workspace => Env::Module,
        FileKind::Repo => Env::Repo,
        FileKind::Vendor => Env::Vendor,
        FileKind::Extension => Env::Bzl,
    }
}

/// The environment of `StarlarkFunctionCallValidationInspection.validateEnvironment` by file name: `MODULE.bazel`
/// (and `*.MODULE.bazel`) → Module, BUILD → Build, REPO → Repo, VENDOR → Vendor, `*.bzl` → Bzl, else none.
/// Deviation: WORKSPACE files get no environment check (HG maps them to BUILD, which reports every
/// WORKSPACE-only function such as `register_toolchains`; the data has no WORKSPACE environment).
pub(crate) fn call_env_of(file_name: &str) -> Option<Env> {
    match file_name {
        "MODULE.bazel" => Some(Env::Module),
        "BUILD" | "BUILD.bazel" => Some(Env::Build),
        "REPO.bazel" => Some(Env::Repo),
        "VENDOR.bazel" => Some(Env::Vendor),
        n if n.ends_with(".MODULE.bazel") => Some(Env::Module),
        n if n.ends_with(".bzl") => Some(Env::Bzl),
        _ => None,
    }
}

/// Last path segment.
pub(crate) fn file_name(path: &str) -> &str {
    paths::file_name(path)
}

/// The directory of a file path.
pub(crate) fn dir_of(path: &str) -> &str {
    paths::parent(path).unwrap_or("")
}

/// Whether the builtins are loaded (an empty set means "unknown").
pub(crate) fn builtins_known(w: &dyn crate::World) -> bool {
    !w.builtins().is_empty()
}

/// The callee as written when it is a (dotted) name (HG `getCalledFunctionName`).
pub(crate) fn callee_name(c: &CallExpr) -> Option<String> {
    c.callee.dotted_name()
}

/// Every statement of the file, pre-order (bodies included), with a flag "directly in the file".
pub(crate) fn for_each_stmt<'a>(f: &'a File, mut cb: impl FnMut(&'a Stmt, bool)) {
    let mut stack: Vec<(&'a Stmt, bool)> = f.stmts.iter().rev().map(|s| (s, true)).collect();
    while let Some((s, top)) = stack.pop() {
        cb(s, top);
        let mut push = |b: &'a [Stmt]| {
            for x in b.iter().rev() {
                stack.push((x, false));
            }
        };
        match s {
            Stmt::Def(d) => push(&d.body),
            Stmt::For(fs) => push(&fs.body),
            Stmt::If(i) => {
                if let Some(b) = &i.else_ {
                    push(b);
                }
                for (_, b) in i.elifs.iter().rev() {
                    push(b);
                }
                push(&i.then);
            }
            _ => {}
        }
    }
}

/// The statement with exactly this range: descends through the statements containing it, locating each level's
/// candidate by binary search (statements are in source order), so a lookup is O(depth · log n) instead of a walk of
/// the whole file (callers do one lookup per call expression). Falls back to a linear scan of a level when the
/// binary-search candidate does not contain the range (out-of-order error recovery).
fn find_stmt(f: &File, range: TextRange) -> Option<&Stmt> {
    let mut level: &[Stmt] = &f.stmts;
    for _ in 0..512 {
        let i = level.partition_point(|s| s.range().start <= range.start);
        let s = i
            .checked_sub(1)
            .and_then(|j| level.get(j))
            .filter(|s| s.range().contains_range(range))
            .or_else(|| level.iter().find(|s| s.range().contains_range(range)))?;
        if s.range() == range {
            // Prefer the innermost statement with the same range only when this one is not a candidate kind.
            if matches!(s, Stmt::Def(_) | Stmt::Assign(_)) {
                return Some(s);
            }
        }
        let next: Option<&[Stmt]> = match s {
            Stmt::Def(d) => Some(&d.body),
            Stmt::For(fs) => Some(&fs.body),
            Stmt::If(st) => std::iter::once(st.then.as_slice())
                .chain(st.elifs.iter().map(|(_, b)| b.as_slice()))
                .chain(st.else_.as_deref())
                .find(|b| b.iter().any(|x| x.range().contains_range(range))),
            _ => None,
        };
        level = next?;
    }
    None
}

/// The `def` statement with exactly this range.
pub(crate) fn find_def(f: &File, range: TextRange) -> Option<&DefStmt> {
    match find_stmt(f, range)? {
        Stmt::Def(d) if d.range == range => Some(d),
        _ => None,
    }
}

/// The assignment statement with exactly this range.
pub(crate) fn find_assign(f: &File, range: TextRange) -> Option<&AssignStmt> {
    match find_stmt(f, range)? {
        Stmt::Assign(a) if a.range == range => Some(a),
        _ => None,
    }
}

/// Every expression of the file (pre-order), including those inside `def` bodies.
pub(crate) fn for_each_expr<'a>(f: &'a File, cb: &mut dyn FnMut(&'a Expr)) {
    // `ast::walk_file` hands out `&Expr` with an anonymous lifetime; walk with an explicit stack instead.
    let mut stack: Vec<&'a Expr> = Vec::new();
    for_each_stmt(f, |s, _| match s {
        Stmt::Expr(e) => stack.push(&e.expr),
        Stmt::Assign(a) => {
            stack.extend(a.targets.iter());
            stack.extend(a.ty.iter());
            stack.extend(a.value.iter());
        }
        Stmt::AugAssign(a) => {
            stack.push(&a.target);
            stack.extend(a.ty.iter());
            stack.extend(a.value.iter());
        }
        Stmt::TypeDecl(t) => stack.push(&t.ty),
        Stmt::Def(d) => {
            for p in &d.params {
                stack.extend(p.ty.iter());
                stack.extend(p.default.iter());
            }
            stack.extend(d.ret.iter());
        }
        Stmt::If(i) => {
            stack.extend(i.cond.iter());
            for (c, _) in &i.elifs {
                stack.extend(c.iter());
            }
        }
        Stmt::For(fs) => {
            stack.extend(fs.target.iter());
            stack.extend(fs.iter.iter());
        }
        Stmt::Return(r) => stack.extend(r.value.iter()),
        Stmt::TypeAlias(t) => stack.extend(t.value.iter()),
        Stmt::Load(_) | Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Error(_) => {}
    });
    // Process in source order: reverse once, then depth-first.
    stack.reverse();
    while let Some(e) = stack.pop() {
        cb(e);
        let before = stack.len();
        for c in expr_children(e) {
            stack.push(c);
        }
        if let Some(slice) = stack.get_mut(before..) {
            slice.reverse();
        }
    }
}

/// Direct child expressions in source order.
pub(crate) fn expr_children(e: &Expr) -> Vec<&Expr> {
    let mut out: Vec<&Expr> = Vec::new();
    match e {
        Expr::List(l) => out.extend(l.elems.iter()),
        Expr::Tuple(t) => out.extend(t.elems.iter()),
        Expr::Dict(d) => {
            for en in &d.entries {
                out.push(&en.key);
                out.extend(en.value.iter());
            }
        }
        Expr::Paren(inner, _) => out.push(inner),
        Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => {
            out.extend(c.element.as_deref());
            out.extend(c.value.as_deref());
            for cl in &c.clauses {
                match cl {
                    CompClause::For { target, iter, .. } => {
                        out.extend(target.iter());
                        out.extend(iter.iter());
                    }
                    CompClause::If { cond, .. } => out.extend(cond.iter()),
                }
            }
        }
        Expr::Call(c) => {
            out.push(&c.callee);
            out.extend(c.args.iter().map(Arg::value));
        }
        Expr::Dot(d) => out.push(&d.object),
        Expr::Index(i) => {
            out.push(&i.object);
            out.extend(i.index.as_deref());
        }
        Expr::Slice(s) => {
            out.push(&s.object);
            out.extend(s.start.as_deref());
            out.extend(s.stop.as_deref());
            out.extend(s.step.as_deref());
        }
        Expr::Unary(u) => out.extend(u.operand.as_deref()),
        Expr::Binary(b) => {
            out.push(&b.lhs);
            out.extend(b.rhs.as_deref());
        }
        Expr::Cond(c) => {
            out.push(&c.then);
            out.extend(c.cond.as_deref());
            out.extend(c.else_.as_deref());
        }
        Expr::Lambda(l) => {
            for p in &l.params {
                out.extend(p.default.iter());
            }
            out.extend(l.body.as_deref());
        }
        Expr::Star(s) => out.extend(s.expr.as_deref()),
        _ => {}
    }
    out
}

/// Every call expression of the file, pre-order.
pub(crate) fn all_calls(f: &File) -> Vec<&CallExpr> {
    let mut out = Vec::new();
    for_each_expr(f, &mut |e| {
        if let Expr::Call(c) = e {
            out.push(c);
        }
    });
    out
}

/// A string literal at an offset and its syntactic context.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StrCtx<'a> {
    pub lit: &'a StrLit,
    /// The literal is an element of a list literal.
    pub in_list: bool,
    /// Name of the named argument whose value is the literal (or the list containing it).
    pub arg_name: Option<&'a str>,
    /// The innermost call that has the literal (or its list) as an argument.
    pub call: Option<&'a CallExpr>,
    /// The literal is directly the `index`-th positional argument of `call`.
    pub positional: Option<usize>,
}

/// The string literal (not bytes) whose range contains `offset` (inclusive at the end), outside `load`.
pub(crate) fn string_at(p: &Parse, offset: u32) -> Option<StrCtx<'_>> {
    let path = query::path_at(&p.file, offset);
    let (last_ix, lit) = path.iter().enumerate().rev().find_map(|(i, n)| match *n {
        NodeRef::Expr(Expr::Str(s)) if s.range.contains_inclusive(offset) => Some((i, s)),
        _ => None,
    })?;
    Some(str_ctx(&path, last_ix, lit))
}

fn str_ctx<'a>(path: &[NodeRef<'a>], ix: usize, lit: &'a StrLit) -> StrCtx<'a> {
    let parent = ix.checked_sub(1).and_then(|i| path.get(i)).copied();
    let in_list = matches!(parent, Some(NodeRef::Expr(Expr::List(_))));
    // The argument holding the literal directly or via its list.
    let arg_pos = if in_list { ix.checked_sub(2) } else { ix.checked_sub(1) };
    let mut arg_name = None;
    let mut call = None;
    let mut positional = None;
    if let Some(NodeRef::Arg(arg)) = arg_pos.and_then(|i| path.get(i)).copied() {
        arg_name = arg.name().map(|n| n.name.as_str());
        if let Some(NodeRef::Expr(Expr::Call(c))) =
            arg_pos.and_then(|i| i.checked_sub(1)).and_then(|i| path.get(i)).copied()
        {
            call = Some(c);
            if !in_list && matches!(arg, Arg::Positional(_)) {
                positional = c.args.iter().position(|a| std::ptr::eq(a, arg));
            }
        }
    }
    StrCtx { lit, in_list, arg_name, call, positional }
}

/// The contexts of every string literal that is directly an argument of a call, or an element of a list literal
/// that is directly an argument — the same [`StrCtx`] as [`string_at`] would report, keyed by the literal's range,
/// computed in one O(file) pass (for whole-file scans; `string_at` per literal would be quadratic).
pub(crate) fn arg_string_contexts(f: &File) -> std::collections::HashMap<TextRange, StrCtx<'_>> {
    let mut out = std::collections::HashMap::new();
    for call in all_calls(f) {
        for (i, arg) in call.args.iter().enumerate() {
            let arg_name = arg.name().map(|n| n.name.as_str());
            match arg.value() {
                Expr::Str(lit) => {
                    let positional = matches!(arg, Arg::Positional(_)).then_some(i);
                    out.insert(lit.range, StrCtx { lit, in_list: false, arg_name, call: Some(call), positional });
                }
                Expr::List(l) => {
                    for e in &l.elems {
                        if let Expr::Str(lit) = e {
                            out.insert(
                                lit.range,
                                StrCtx { lit, in_list: true, arg_name, call: Some(call), positional: None },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The innermost call whose argument list (between the parentheses) contains `offset`, with the index of the
/// argument at the caret.
pub(crate) fn call_at(p: &Parse, offset: u32) -> Option<(&CallExpr, Option<usize>)> {
    let path = query::path_at(&p.file, offset);
    for n in path.iter().rev() {
        if let NodeRef::Expr(Expr::Call(c)) = n {
            let inner_end = c.rparen.map_or(c.range.end, |r| r.start);
            if offset >= c.lparen.end && offset <= inner_end {
                let arg = c.args.iter().position(|a| a.range().contains_inclusive(offset));
                return Some((c, arg));
            }
        }
    }
    None
}

/// Whether `call` is the value of a top-level statement (HG `call.parent.parent is StarlarkFile`).
pub(crate) fn is_top_level_call(f: &File, call: &CallExpr) -> bool {
    // Binary search for the statement starting at or before the call (one lookup per call: keep it O(log n)).
    let i = f.stmts.partition_point(|s| s.range().start <= call.range.start);
    let lo = i.saturating_sub(2);
    f.stmts.get(lo..i.min(f.stmts.len())).unwrap_or_default().iter().any(|s| {
        let e = match s {
            Stmt::Expr(e) => Some(&e.expr),
            Stmt::Assign(a) => a.value.as_ref(),
            Stmt::AugAssign(a) => a.value.as_ref(),
            _ => None,
        };
        matches!(e, Some(Expr::Call(c)) if c.range == call.range)
    })
}

/// Compact source-like rendering of an expression (for signatures and hovers when no text is available).
pub(crate) fn render_expr(e: &Expr, budget: usize) -> String {
    let mut out = String::new();
    render(e, &mut out, budget, 0);
    if out.len() > budget {
        let mut cut = budget.min(out.len());
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push('…');
    }
    out
}

fn render(e: &Expr, out: &mut String, budget: usize, depth: u32) {
    if out.len() > budget || depth > 8 {
        return;
    }
    let list = |items: &[Expr], out: &mut String| {
        for (i, x) in items.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            render(x, out, budget, depth + 1);
        }
    };
    match e {
        Expr::Ident(i) => out.push_str(&i.name),
        Expr::Int(l) | Expr::Float(l) | Expr::Bool(l) => out.push_str(&l.text),
        Expr::Str(s) | Expr::Bytes(s) => {
            out.push('"');
            for c in s.value.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Expr::None_(_) => out.push_str("None"),
        Expr::List(l) => {
            out.push('[');
            list(&l.elems, out);
            out.push(']');
        }
        Expr::Tuple(t) => {
            out.push('(');
            list(&t.elems, out);
            if t.elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        Expr::Paren(inner, _) => {
            if matches!(inner.as_ref(), Expr::Tuple(_)) {
                render(inner, out, budget, depth + 1);
            } else {
                out.push('(');
                render(inner, out, budget, depth + 1);
                out.push(')');
            }
        }
        Expr::Dict(d) => {
            out.push('{');
            for (i, en) in d.entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                render(&en.key, out, budget, depth + 1);
                if let Some(v) = &en.value {
                    out.push_str(": ");
                    render(v, out, budget, depth + 1);
                }
            }
            out.push('}');
        }
        Expr::Call(c) => {
            render(&c.callee, out, budget, depth + 1);
            out.push('(');
            for (i, a) in c.args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                match a {
                    Arg::Positional(v) => render(v, out, budget, depth + 1),
                    Arg::Named { name, value, .. } => {
                        out.push_str(&name.name);
                        out.push_str(" = ");
                        render(value, out, budget, depth + 1);
                    }
                    Arg::Star(v, _) => {
                        out.push('*');
                        render(v, out, budget, depth + 1);
                    }
                    Arg::StarStar(v, _) => {
                        out.push_str("**");
                        render(v, out, budget, depth + 1);
                    }
                }
            }
            out.push(')');
        }
        Expr::Dot(d) => {
            render(&d.object, out, budget, depth + 1);
            out.push('.');
            if let Some(n) = &d.name {
                out.push_str(&n.name);
            }
        }
        Expr::Unary(u) => {
            out.push_str(match u.op {
                UnaryOp::Not => "not ",
                UnaryOp::Neg => "-",
                UnaryOp::Pos => "+",
                UnaryOp::Invert => "~",
            });
            if let Some(x) = &u.operand {
                render(x, out, budget, depth + 1);
            }
        }
        Expr::Binary(b) => {
            render(&b.lhs, out, budget, depth + 1);
            out.push(' ');
            out.push_str(b.op.as_str());
            out.push(' ');
            if let Some(x) = &b.rhs {
                render(x, out, budget, depth + 1);
            }
        }
        Expr::Ellipsis(_) => out.push_str("..."),
        _ => out.push('…'),
    }
}

/// `text[range]`, or `""` when out of bounds.
pub(crate) fn slice(text: &str, r: TextRange) -> &str {
    text.get(r.as_usize()).unwrap_or("")
}
