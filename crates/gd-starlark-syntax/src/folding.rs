//! Folding (HG `folding/StarlarkFoldingBuilder.kt` + IntelliJ custom regions), line-based for the syntax provider.
//!
//! As in HG: every multi-line call (from the callee), list literal and parenthesized expression, and `# region` /
//! `# endregion` (also `<editor-fold>`) pairs within one statement list. Added for OpenIDEA (DESIGN §2.4.2): dicts,
//! comprehensions, `def`/`if`/`elif`/`else`/`for` blocks, runs of full-line comments and `load` blocks (Imports).
//! Folds are sorted by start line (outer first), unique per line pair, and span at least two lines.
use super::Parse;
use crate::ast::{self, Expr, Stmt, Visitor};
use crate::lexer::{Kw, Token, TokenKind as T};
use gd_core::{LineIndex, TextRange};

/// Kind of a fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldKind {
    /// Code blocks, brackets and custom regions.
    Region,
    /// Comment runs.
    Comment,
    /// `load` blocks.
    Imports,
}

impl FoldKind {
    /// The syntax-provider fold kind string.
    pub fn as_sdk_str(self) -> &'static str {
        match self {
            FoldKind::Region => "region",
            FoldKind::Comment => "comment",
            FoldKind::Imports => "imports",
        }
    }
}

/// A foldable range of lines (the first stays visible).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fold {
    /// 0-based first line.
    pub start_line: u32,
    /// 0-based last line (> `start_line`).
    pub end_line: u32,
    /// Kind.
    pub kind: FoldKind,
}

struct Folder<'a> {
    li: &'a LineIndex,
    out: Vec<Fold>,
}

impl Folder<'_> {
    fn add(&mut self, range: TextRange, kind: FoldKind) {
        let start = self.li.line_of(range.start);
        let end = self.li.line_of(range.end.saturating_sub(1).max(range.start));
        if end > start {
            self.out.push(Fold { start_line: start, end_line: end, kind });
        }
    }
}

impl Visitor for Folder<'_> {
    fn visit_expr(&mut self, e: &Expr) {
        match e {
            Expr::Call(_)
            | Expr::List(_)
            | Expr::Paren(..)
            | Expr::Dict(_)
            | Expr::ListComp(_)
            | Expr::DictComp(_)
            | Expr::Generator(_) => self.add(e.range(), FoldKind::Region),
            Expr::Tuple(t) if t.elems.is_empty() => self.add(t.range, FoldKind::Region),
            _ => {}
        }
    }
}

/// Index of the first token starting at or after `offset`.
fn token_at(tokens: &[Token], offset: u32) -> usize {
    tokens.partition_point(|t| t.range.start < offset)
}

/// Start of the last `else` keyword token before `before`.
fn else_before(tokens: &[Token], before: u32) -> Option<u32> {
    let i = token_at(tokens, before);
    tokens.get(..i)?.iter().rev().find(|t| t.kind == T::Keyword(Kw::Else)).map(|t| t.range.start)
}

fn block_end(b: &[Stmt]) -> Option<u32> {
    b.last().map(|s| s.range().end)
}

/// Statement blocks: defs, ifs (per clause), fors.
fn block_folds(f: &mut Folder<'_>, tokens: &[Token], stmts: &[Stmt]) {
    let mut stack: Vec<&[Stmt]> = vec![stmts];
    while let Some(list) = stack.pop() {
        for s in list {
            match s {
                Stmt::Def(d) => {
                    f.add(d.range, FoldKind::Region);
                    stack.push(&d.body);
                }
                Stmt::For(fs) => {
                    f.add(fs.range, FoldKind::Region);
                    stack.push(&fs.body);
                }
                Stmt::If(i) => {
                    if let Some(end) = block_end(&i.then) {
                        f.add(TextRange::new(i.range.start, end), FoldKind::Region);
                    }
                    stack.push(&i.then);
                    for (cond, body) in &i.elifs {
                        if let (Some(c), Some(end)) = (cond, block_end(body)) {
                            f.add(TextRange::new(c.range().start, end), FoldKind::Region);
                        }
                        stack.push(body);
                    }
                    if let Some(body) = &i.else_ {
                        if let (Some(first), Some(end)) = (body.first(), block_end(body))
                            && let Some(kw) = else_before(tokens, first.range().start)
                        {
                            f.add(TextRange::new(kw, end), FoldKind::Region);
                        }
                        stack.push(body);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Visual indent of the line containing `offset` (tabs to the next multiple of 8).
fn line_indent(text: &str, li: &LineIndex, offset: u32) -> u32 {
    let start = li.line_start(li.line_of(offset)).unwrap_or(0);
    let mut indent = 0u32;
    for b in text.as_bytes().get(start as usize..).unwrap_or(&[]) {
        match b {
            b' ' => indent += 1,
            b'\t' => indent = (indent / 8 + 1) * 8,
            _ => break,
        }
    }
    indent
}

/// A statement list in which `# region` markers pair up (HG `isCustomFoldingRoot`: the file or one statement list).
struct Scope {
    depth: u32,
    /// End of the header (the last code token before the first statement).
    header_end: u32,
    first_start: u32,
    last_end: u32,
    /// Start of the first code token after the block (or the text end).
    next_code: u32,
    indent: u32,
}

fn collect_scopes(text: &str, li: &LineIndex, tokens: &[Token], stmts: &[Stmt]) -> Vec<Scope> {
    let code_before = |offset: u32| -> u32 {
        let i = token_at(tokens, offset);
        tokens.get(..i).and_then(|ts| ts.iter().rev().find(|t| !t.kind.is_trivia())).map_or(0, |t| t.range.end)
    };
    let code_after = |offset: u32| -> u32 {
        let i = token_at(tokens, offset);
        tokens
            .get(i..)
            .and_then(|ts| ts.iter().find(|t| !t.kind.is_trivia()))
            .map_or(text.len() as u32, |t| t.range.start)
    };
    let mut scopes = Vec::new();
    let mut stack: Vec<(&[Stmt], u32)> = vec![(stmts, 0)];
    while let Some((list, depth)) = stack.pop() {
        if depth > 0
            && let (Some(first), Some(last)) = (list.first(), list.last())
        {
            let first_start = first.range().start;
            let last_end = last.range().end;
            // Inline suites (`if x: pass`) are not separate scopes for comment lines.
            if li.line_of(code_before(first_start)) < li.line_of(first_start) {
                scopes.push(Scope {
                    depth,
                    header_end: code_before(first_start),
                    first_start,
                    last_end,
                    next_code: code_after(last_end),
                    indent: line_indent(text, li, first_start),
                });
            }
        }
        for s in list {
            match s {
                Stmt::Def(d) => stack.push((&d.body, depth + 1)),
                Stmt::For(f) => stack.push((&f.body, depth + 1)),
                Stmt::If(i) => {
                    stack.push((&i.then, depth + 1));
                    for (_, b) in &i.elifs {
                        stack.push((b, depth + 1));
                    }
                    if let Some(b) = &i.else_ {
                        stack.push((b, depth + 1));
                    }
                }
                _ => {}
            }
        }
    }
    scopes
}

enum Marker {
    Start,
    End,
}

fn region_marker(comment: &str) -> Option<Marker> {
    let body = comment.trim_start_matches('#').trim_start();
    let word_end = |rest: &str| rest.is_empty() || rest.starts_with(char::is_whitespace);
    if let Some(rest) = body.strip_prefix("endregion")
        && word_end(rest)
    {
        return Some(Marker::End);
    }
    if let Some(rest) = body.strip_prefix("region")
        && word_end(rest)
    {
        return Some(Marker::Start);
    }
    if body.starts_with("<editor-fold") {
        return Some(Marker::Start);
    }
    if body.starts_with("</editor-fold") {
        return Some(Marker::End);
    }
    None
}

/// Calls, lists, dicts, defs, `# region`, comment runs, load blocks (Imports).
pub fn folds(p: &Parse, text: &str, li: &gd_core::LineIndex) -> Vec<Fold> {
    let mut f = Folder { li, out: Vec::new() };
    let tokens = &p.tokens;

    // load blocks: consecutive top-level load statements.
    let mut i = 0usize;
    let stmts = &p.file.stmts;
    while let Some(s) = stmts.get(i) {
        if let Stmt::Load(first) = s {
            let mut end = first.range.end;
            let mut j = i + 1;
            while let Some(Stmt::Load(l)) = stmts.get(j) {
                end = l.range.end;
                j += 1;
            }
            f.add(TextRange::new(first.range.start, end), FoldKind::Imports);
            i = j;
        } else {
            i += 1;
        }
    }

    // Comments: runs of full-line comments, and region markers per scope.
    let scopes = collect_scopes(text, li, tokens, stmts);
    let mut open: Vec<(usize, u32)> = Vec::new(); // (scope id + 1 or 0 for the file, start line)
    let mut run: Option<(u32, u32)> = None; // (first line, last line)
    let mut line_start_flag = true;
    for t in tokens {
        match t.kind {
            T::Newline => {
                line_start_flag = true;
                continue;
            }
            T::Whitespace => continue,
            T::Comment => {
                let line = li.line_of(t.range.start);
                let comment = text.get(t.range.as_usize()).unwrap_or("");
                let marker = region_marker(comment);
                if line_start_flag && marker.is_none() {
                    run = match run {
                        Some((first, last)) if last + 1 == line => Some((first, line)),
                        other => {
                            if let Some((first, last)) = other
                                && last > first
                            {
                                f.out.push(Fold { start_line: first, end_line: last, kind: FoldKind::Comment });
                            }
                            Some((line, line))
                        }
                    };
                }
                if let Some(m) = marker {
                    let indent = line_indent(text, li, t.range.start);
                    let c = t.range.start;
                    let scope = scopes
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| {
                            (c >= s.first_start && c <= s.last_end)
                                || (c > s.header_end && c < s.first_start && indent >= s.indent)
                                || (c > s.last_end && c < s.next_code && indent >= s.indent)
                        })
                        .max_by_key(|(_, s)| s.depth)
                        .map_or(0, |(id, _)| id + 1);
                    match m {
                        Marker::Start => open.push((scope, line)),
                        Marker::End => {
                            if let Some(pos) = open.iter().rposition(|(s, _)| *s == scope) {
                                let (_, start) = open.remove(pos);
                                if line > start {
                                    f.out.push(Fold { start_line: start, end_line: line, kind: FoldKind::Region });
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if t.kind != T::Comment {
            // Code ends a comment run.
            if let Some((first, last)) = run.take()
                && last > first
            {
                f.out.push(Fold { start_line: first, end_line: last, kind: FoldKind::Comment });
            }
        }
        line_start_flag = false;
    }
    if let Some((first, last)) = run
        && last > first
    {
        f.out.push(Fold { start_line: first, end_line: last, kind: FoldKind::Comment });
    }

    // Statement blocks and expressions.
    block_folds(&mut f, tokens, stmts);
    ast::walk_file(&p.file, &mut f);

    let mut out = f.out;
    let rank = |k: FoldKind| match k {
        FoldKind::Imports => 0,
        FoldKind::Comment => 1,
        FoldKind::Region => 2,
    };
    out.sort_by(|a, b| {
        a.start_line.cmp(&b.start_line).then(b.end_line.cmp(&a.end_line)).then(rank(a.kind).cmp(&rank(b.kind)))
    });
    out.dedup_by(|b, a| a.start_line == b.start_line && a.end_line == b.end_line);
    out
}
