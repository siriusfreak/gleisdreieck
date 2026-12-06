//! Extend selection (HG `StarlarkStringLiteralSelectioner` + the platform's tree-based selection).
use crate::Parse;
use crate::ast::Expr;
use crate::lexer::TokenKind as T;
use crate::query::{self, NodeRef};
use gd_core::TextRange;

/// Selection ranges at `offset`, innermost → outermost (with a string-content step): the word/token, the string
/// content, then every enclosing node (argument lists of calls included), finally the whole text. Each range
/// strictly contains the previous one.
pub fn selection_ranges(p: &Parse, text: &str, offset: u32) -> Vec<TextRange> {
    let mut cands: Vec<TextRange> = Vec::new();
    // The token under the caret (or the word ending at it).
    let i = p.tokens.partition_point(|t| t.range.end <= offset);
    let at = p.tokens.get(i).filter(|t| t.range.start <= offset && !t.kind.is_trivia());
    let before = i.checked_sub(1).and_then(|j| p.tokens.get(j)).filter(|t| {
        t.range.end == offset && matches!(t.kind, T::Ident | T::Int | T::Float | T::String | T::Bytes | T::Keyword(_))
    });
    if let Some(t) = at.or(before) {
        if let Some(info) = crate::lexer::string_info(text, t)
            && info.content.contains_inclusive(offset)
            && !info.content.is_empty()
        {
            cands.push(info.content);
        }
        cands.push(t.range);
    }
    let path = query::path_at(&p.file, offset);
    for n in path.iter().rev() {
        if let NodeRef::Expr(Expr::Call(c)) = n
            && let Some(rp) = c.rparen
        {
            let inner = TextRange::new(c.lparen.end, rp.start);
            if inner.contains_inclusive(offset) && !inner.is_empty() {
                cands.push(inner);
            }
            let args = TextRange::new(c.lparen.start, rp.end);
            if args.contains_inclusive(offset) {
                cands.push(args);
            }
        }
        cands.push(n.range());
    }
    cands.push(p.file.range);
    let mut out: Vec<TextRange> = Vec::with_capacity(cands.len());
    for r in cands {
        if !r.contains_inclusive(offset) {
            continue;
        }
        match out.last() {
            Some(last) if !(r.contains_range(*last) && r != *last) => {}
            _ => out.push(r),
        }
    }
    out
}
