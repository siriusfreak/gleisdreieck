//! Semantic tokens (port of HG `StarlarkSemanticHighlighting` + `StarlarkFunctionAnnotator`; docs/DESIGN.md
//! §4.7.8): `type` soft keyword, named-argument names and their `=`, `def` names, type parameters (declarations and
//! uses in types), callees of top-level calls in BUILD / MODULE files (HG `isBazelFileTopLevelCall`), parameter
//! names and names bound by `load`.

use crate::SemKind;
use crate::scope::{Analysis, BindKind};
use crate::util;
use gd_core::TextRange;
use gd_starlark_syntax::ast::{Arg, Expr, Stmt};
use gd_starlark_syntax::lexer::{Op, TokenKind};
use gd_starlark_syntax::{FileKind, Parse};

pub(crate) fn semantic_tokens(p: &Parse, a: &Analysis, kind: FileKind) -> Vec<(TextRange, SemKind)> {
    let mut out: Vec<(TextRange, SemKind)> = Vec::new();
    util::for_each_stmt(&p.file, |s, top| match s {
        Stmt::TypeAlias(t) => {
            // The statement starts with the `type` soft keyword.
            if t.range.len() >= 4 && t.name.range.start >= t.range.start + 4 {
                out.push((TextRange::new(t.range.start, t.range.start + 4), SemKind::TypeKeyword));
            }
        }
        Stmt::Def(d) if !d.name.name.is_empty() => out.push((d.name.range, SemKind::FunctionDeclaration)),
        Stmt::Expr(e) if top && matches!(kind, FileKind::Build | FileKind::Module) => {
            if let Expr::Call(c) = &e.expr
                && let Expr::Ident(i) = c.callee.as_ref()
            {
                out.push((i.range, SemKind::BuildCallee));
            }
        }
        _ => {}
    });
    util::for_each_expr(&p.file, &mut |e| {
        if let Expr::Call(c) = e {
            for arg in &c.args {
                if let Arg::Named { name, .. } = arg
                    && !name.name.is_empty()
                {
                    out.push((name.range, SemKind::NamedArgument));
                    if let Some(eq) = next_token(p, name.range.end)
                        && eq.kind == TokenKind::Op(Op::Assign)
                    {
                        out.push((eq.range, SemKind::NamedArgument));
                    }
                }
            }
        }
    });
    for b in &a.bindings {
        match b.kind {
            BindKind::TypeParam => out.push((b.range, SemKind::TypeParameter)),
            BindKind::Param(_) => out.push((b.range, SemKind::Parameter)),
            BindKind::Load { .. } => out.push((b.range, SemKind::LoadedSymbol)),
            _ => {}
        }
    }
    for r in &a.refs {
        if r.own.is_some() {
            continue;
        }
        let Some(b) = r.target.and_then(|t| a.binding(t)) else { continue };
        match b.kind {
            BindKind::TypeParam if r.in_type => out.push((r.range, SemKind::TypeParameter)),
            BindKind::Param(_) => out.push((r.range, SemKind::Parameter)),
            BindKind::Load { .. } => out.push((r.range, SemKind::LoadedSymbol)),
            _ => {}
        }
    }
    out.sort_by_key(|(r, _)| (r.start, r.end));
    let mut result: Vec<(TextRange, SemKind)> = Vec::with_capacity(out.len());
    for (r, k) in out {
        if r.is_empty() {
            continue;
        }
        match result.last() {
            Some((last, _)) if last.end > r.start => {}
            _ => result.push((r, k)),
        }
    }
    result
}

/// The first non-trivia token starting at or after `offset`.
fn next_token(p: &Parse, offset: u32) -> Option<&gd_starlark_syntax::lexer::Token> {
    let i = p.tokens.partition_point(|t| t.range.start < offset);
    p.tokens.get(i..)?.iter().find(|t| !t.kind.is_trivia() && t.kind != TokenKind::Newline)
}
