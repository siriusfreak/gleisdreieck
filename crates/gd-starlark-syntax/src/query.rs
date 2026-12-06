//! Helpers used by sema, runtest and the plugin.
use super::{Parse, ast};
use crate::ast::{Arg, Expr, Stmt};
use gd_core::{LineIndex, TextRange};

/// A top-level call statement `callee(…, name = "…")`.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleCall<'a> {
    /// The call.
    pub call: &'a ast::CallExpr,
    /// The called name.
    pub callee_name: &'a str,
    /// The `name = "…"` literal, if any.
    pub name: Option<&'a ast::StrLit>,
}

/// Expression statements at file top level that are calls of a plain name.
pub fn top_level_calls(f: &ast::File) -> Vec<RuleCall<'_>> {
    let mut out = Vec::new();
    for s in &f.stmts {
        if let Stmt::Expr(es) = s
            && let Expr::Call(call) = &es.expr
            && let Expr::Ident(callee) = call.callee.as_ref()
        {
            let name = named_arg(call, "name").and_then(Expr::as_str);
            out.push(RuleCall { call, callee_name: callee.name.as_str(), name });
        }
    }
    out
}

/// The value of the (first) named argument `name`.
pub fn named_arg<'a>(c: &'a ast::CallExpr, name: &str) -> Option<&'a ast::Expr> {
    c.args.iter().find_map(|a| match a {
        Arg::Named { name: n, value, .. } if n.name == name => Some(value),
        _ => None,
    })
}

/// String literals of a list/tuple of string literals (+ concatenations of such lists, parentheses ignored).
/// Non-string elements are skipped; a bare string is not a list and yields nothing.
pub fn string_list(e: &ast::Expr) -> Vec<&ast::StrLit> {
    let mut out = Vec::new();
    let mut stack = vec![e];
    // Left-to-right: process the stack as a work list, pushing the right operand first.
    while let Some(e) = stack.pop() {
        match e.unparen() {
            Expr::List(l) => out.extend(l.elems.iter().filter_map(|x| x.unparen().as_str())),
            Expr::Tuple(t) => out.extend(t.elems.iter().filter_map(|x| x.unparen().as_str())),
            Expr::Binary(b) if b.op == ast::BinOp::Add => {
                if let Some(r) = &b.rhs {
                    stack.push(r);
                }
                stack.push(&b.lhs);
            }
            _ => {}
        }
    }
    out
}

/// A node on the path from the file root to an offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NodeRef<'a> {
    /// A statement.
    Stmt(&'a ast::Stmt),
    /// An expression.
    Expr(&'a ast::Expr),
    /// A call argument.
    Arg(&'a ast::Arg),
    /// A parameter.
    Param(&'a ast::Param),
}

impl NodeRef<'_> {
    /// The node's range.
    pub fn range(&self) -> TextRange {
        match self {
            NodeRef::Stmt(s) => s.range(),
            NodeRef::Expr(e) => e.range(),
            NodeRef::Arg(a) => a.range(),
            NodeRef::Param(p) => p.range,
        }
    }
}

fn push_e<'a>(out: &mut Vec<NodeRef<'a>>, e: Option<&'a Expr>) {
    if let Some(e) = e {
        out.push(NodeRef::Expr(e));
    }
}

/// The child nodes of `n` in source order.
pub(crate) fn children<'a>(n: NodeRef<'a>) -> Vec<NodeRef<'a>> {
    let mut out = Vec::new();
    let stmts = |out: &mut Vec<NodeRef<'a>>, b: &'a [Stmt]| out.extend(b.iter().map(NodeRef::Stmt));
    match n {
        NodeRef::Stmt(s) => match s {
            Stmt::Expr(e) => out.push(NodeRef::Expr(&e.expr)),
            Stmt::Assign(a) => {
                out.extend(a.targets.iter().map(NodeRef::Expr));
                push_e(&mut out, a.ty.as_ref());
                push_e(&mut out, a.value.as_ref());
            }
            Stmt::AugAssign(a) => {
                out.push(NodeRef::Expr(&a.target));
                push_e(&mut out, a.ty.as_ref());
                push_e(&mut out, a.value.as_ref());
            }
            Stmt::TypeDecl(t) => out.push(NodeRef::Expr(&t.ty)),
            Stmt::Def(d) => {
                out.extend(d.params.iter().map(NodeRef::Param));
                push_e(&mut out, d.ret.as_ref());
                stmts(&mut out, &d.body);
            }
            Stmt::If(i) => {
                push_e(&mut out, i.cond.as_ref());
                stmts(&mut out, &i.then);
                for (c, b) in &i.elifs {
                    push_e(&mut out, c.as_ref());
                    stmts(&mut out, b);
                }
                if let Some(b) = &i.else_ {
                    stmts(&mut out, b);
                }
            }
            Stmt::For(f) => {
                push_e(&mut out, f.target.as_ref());
                push_e(&mut out, f.iter.as_ref());
                stmts(&mut out, &f.body);
            }
            Stmt::Return(r) => push_e(&mut out, r.value.as_ref()),
            Stmt::TypeAlias(t) => push_e(&mut out, t.value.as_ref()),
            Stmt::Load(_) | Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Error(_) => {}
        },
        NodeRef::Param(p) => {
            push_e(&mut out, p.ty.as_ref());
            push_e(&mut out, p.default.as_ref());
        }
        NodeRef::Arg(a) => out.push(NodeRef::Expr(a.value())),
        NodeRef::Expr(e) => match e {
            Expr::List(l) => out.extend(l.elems.iter().map(NodeRef::Expr)),
            Expr::Tuple(t) => out.extend(t.elems.iter().map(NodeRef::Expr)),
            Expr::Dict(d) => {
                for en in &d.entries {
                    out.push(NodeRef::Expr(&en.key));
                    push_e(&mut out, en.value.as_ref());
                }
            }
            Expr::Paren(inner, _) => out.push(NodeRef::Expr(inner)),
            Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => {
                push_e(&mut out, c.element.as_deref());
                push_e(&mut out, c.value.as_deref());
                for cl in &c.clauses {
                    match cl {
                        ast::CompClause::For { target, iter, .. } => {
                            push_e(&mut out, target.as_ref());
                            push_e(&mut out, iter.as_ref());
                        }
                        ast::CompClause::If { cond, .. } => push_e(&mut out, cond.as_ref()),
                    }
                }
            }
            Expr::Call(c) => {
                out.push(NodeRef::Expr(&c.callee));
                out.extend(c.args.iter().map(NodeRef::Arg));
            }
            Expr::Dot(d) => out.push(NodeRef::Expr(&d.object)),
            Expr::Index(i) => {
                out.push(NodeRef::Expr(&i.object));
                push_e(&mut out, i.index.as_deref());
            }
            Expr::Slice(s) => {
                out.push(NodeRef::Expr(&s.object));
                push_e(&mut out, s.start.as_deref());
                push_e(&mut out, s.stop.as_deref());
                push_e(&mut out, s.step.as_deref());
            }
            Expr::Unary(u) => push_e(&mut out, u.operand.as_deref()),
            Expr::Binary(b) => {
                out.push(NodeRef::Expr(&b.lhs));
                push_e(&mut out, b.rhs.as_deref());
            }
            Expr::Cond(c) => {
                out.push(NodeRef::Expr(&c.then));
                push_e(&mut out, c.cond.as_deref());
                push_e(&mut out, c.else_.as_deref());
            }
            Expr::Lambda(l) => {
                out.extend(l.params.iter().map(NodeRef::Param));
                push_e(&mut out, l.body.as_deref());
            }
            Expr::Star(s) => push_e(&mut out, s.expr.as_deref()),
            Expr::Ident(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bytes(_)
            | Expr::Bool(_)
            | Expr::None_(_)
            | Expr::Ellipsis(_)
            | Expr::Error(_) => {}
        },
    }
    out
}

/// The child containing `offset`: the first one with `start <= offset < end`, else the last one ending exactly at
/// `offset` (a caret right after a node), ignoring empty error nodes.
fn pick<'a>(items: &[NodeRef<'a>], offset: u32) -> Option<NodeRef<'a>> {
    if let Some(n) = items.iter().find(|n| n.range().contains(offset)) {
        return Some(*n);
    }
    items.iter().rev().find(|n| !n.range().is_empty() && n.range().end == offset).copied()
}

/// Nodes containing `offset`, outermost first (innermost last). A caret right after a node counts as inside it.
pub fn path_at(f: &ast::File, offset: u32) -> Vec<NodeRef<'_>> {
    let mut out = Vec::new();
    let mut level: Vec<NodeRef<'_>> = f.stmts.iter().map(NodeRef::Stmt).collect();
    while let Some(n) = pick(&level, offset) {
        out.push(n);
        level = children(n);
    }
    out
}

/// A BUILD-file rule target (call with `name = "lit"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildTarget {
    /// Rule kind: the callee as written (`cc_library`, `native.genrule`).
    pub kind: String,
    /// Target name (unescaped value of the `name` literal).
    pub name: String,
    /// Content range of the `name` literal (between the quotes).
    pub name_range: TextRange,
    /// Range of the callee.
    pub callee_range: TextRange,
    /// Range of the whole call.
    pub call_range: TextRange,
    /// String values of `tags = [...]`.
    pub tags: Vec<String>,
    /// 0-based line of the call.
    pub line: u32,
}

/// Rule targets of a BUILD file: top-level call statements whose callee is a (dotted) name and that have a
/// `name = "<string literal>"` argument (HG `StarlarkCallExpression.isRuleTarget`).
pub fn build_targets(p: &Parse, text: &str) -> Vec<BuildTarget> {
    let li = LineIndex::new(text);
    let mut out = Vec::new();
    for s in &p.file.stmts {
        let Stmt::Expr(es) = s else { continue };
        let Expr::Call(call) = &es.expr else { continue };
        let Some(kind) = call.callee.dotted_name() else { continue };
        let Some(name) = named_arg(call, "name").and_then(Expr::as_str) else { continue };
        let tags = named_arg(call, "tags").map(string_list).unwrap_or_default();
        out.push(BuildTarget {
            kind,
            name: name.value.clone(),
            name_range: name.content_range,
            callee_range: call.callee.range(),
            call_range: call.range,
            tags: tags.into_iter().map(|t| t.value.clone()).collect(),
            line: li.line_of(call.range.start),
        });
    }
    out
}
