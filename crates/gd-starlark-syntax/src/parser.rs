//! Error-tolerant recursive-descent parser over the logical token stream.
//!
//! Port of HG `parser/Starlark.bnf` (Grammar-Kit) and `parser/StarlarkParserUtil.kt`. The Grammar-Kit behaviour is
//! reproduced by hand: a *pinned* rule keeps parsing its remaining items after a missing one (reporting
//! "… expected"), `recoverWhile` predicates skip tokens into one error, and the external rules (`statementEnd`,
//! `expectColon`, `statementExpected`, `unexpectedIndent`, `unexpectedStatementToken`, `atLineStart`, `atSameLine`)
//! are ported one to one. Messages come from HG `StarlarkBundle.properties` (`parser.*`) or follow the
//! Grammar-Kit forms (`<expression> expected, got 'x'`, `'x' unexpected`).
//!
//! Robustness (DESIGN D12): every loop consumes a token or stops, recursion is bounded by [`NEST_LIMIT`] and the
//! tree depth (including left-deep operator/postfix chains) by [`TREE_LIMIT`]; past a limit the rest of the text
//! becomes one error.

use crate::SyntaxError;
use crate::ast::*;
use crate::lexer::{self, Kw, LogicalStream, Op, Token, TokenKind as T};
use gd_core::TextRange;

/// Maximum recursion depth (nested brackets, unary operators, blocks, …). Each bracket level costs about two.
const NEST_LIMIT: u32 = 100;
/// Maximum depth of the produced tree (nesting plus operator and postfix chains), bounding the recursion of
/// `Drop`, `Clone`, `PartialEq`, `walk_*` and every other tree traversal (measured: release builds handle about twice
/// this depth on a 1 MiB stack, the wasm default).
const TREE_LIMIT: u32 = 1000;
/// Longest token text quoted in a message.
const MAX_QUOTED: usize = 40;

const MSG_EXPECTED_COLON: &str = "':' expected";
const MSG_UNEXPECTED_INDENT: &str = "Unexpected indent";
const MSG_INCONSISTENT_DEDENT: &str = "Unindent does not match any outer indentation level";
const MSG_END_OF_STATEMENT: &str = "End of statement expected";
const MSG_INDENT_EXPECTED: &str = "Indent expected";
const MSG_EXPECTED_COMMA: &str = "',' expected";
const MSG_TOO_DEEP: &str = "Code is nested too deeply";

fn statement_expected_found(k: T) -> String {
    format!("Statement expected, found {}", k.debug_name())
}

/// Tokens that start an expression (HG `expression_start`).
fn is_expr_start(k: T) -> bool {
    matches!(
        k,
        T::Ident
            | T::Int
            | T::Float
            | T::String
            | T::Bytes
            | T::Ellipsis
            | T::LParen
            | T::LBracket
            | T::LBrace
            | T::Keyword(Kw::None | Kw::True | Kw::False | Kw::Lambda | Kw::Not)
            | T::Op(Op::Minus | Op::Plus | Op::Tilde | Op::Star)
    )
}

/// Tokens that start a `starred_operand` (an expression without `lambda`/`not`).
fn is_operand_start(k: T) -> bool {
    is_expr_start(k) && !matches!(k, T::Keyword(Kw::Lambda | Kw::Not))
}

fn is_double_star_start(k: T) -> bool {
    is_expr_start(k) || k == T::Op(Op::StarStar)
}

fn is_param_start(k: T) -> bool {
    matches!(k, T::Ident | T::Op(Op::Star | Op::StarStar))
}

fn can_start_simple(k: T) -> bool {
    is_expr_start(k) || matches!(k, T::Keyword(Kw::Pass | Kw::Break | Kw::Continue | Kw::Return | Kw::Load))
}

/// HG `StarlarkTokenSets.NO_STATEMENT_STARTS`.
fn is_no_statement_start(k: T) -> bool {
    match k {
        T::Op(o) => o.is_aug_assign() || o == Op::Assign,
        T::RParen | T::RBracket | T::RBrace | T::Comma | T::Colon | T::Arrow | T::Dot | T::Semicolon => true,
        T::Keyword(Kw::Else | Kw::Elif | Kw::In | Kw::And | Kw::Or) => true,
        _ => false,
    }
}

pub(crate) struct Parser<'a> {
    text: &'a str,
    toks: Vec<Token>,
    nl: Vec<bool>,
    pos: usize,
    last_end: u32,
    errors: Vec<SyntaxError>,
    /// HG `STATEMENT_START_OFFSET`: a statement may start at this token after a `statementEnd` error.
    stmt_start: Option<usize>,
    /// A Grammar-Kit "expected" message for the recovery that starts at this token.
    expected: Option<(usize, String)>,
    nest: u32,
    tree: u32,
    aborted: Option<u32>,
}

type Stop = fn(&Parser<'_>) -> bool;

impl<'a> Parser<'a> {
    pub(crate) fn new(text: &'a str, stream: LogicalStream) -> Self {
        Parser {
            text,
            toks: stream.tokens,
            nl: stream.nl_before,
            pos: 0,
            last_end: 0,
            errors: Vec::new(),
            stmt_start: None,
            expected: None,
            nest: 0,
            tree: 0,
            aborted: None,
        }
    }

    pub(crate) fn finish(mut self) -> (File, Vec<SyntaxError>) {
        let mut stmts = self.file();
        if let Some(at) = self.aborted {
            let range = TextRange::new(at, self.text.len() as u32);
            stmts.push(Stmt::Error(ErrorNode { message: MSG_TOO_DEEP.to_string(), range }));
        }
        (File { stmts, range: TextRange::new(0, self.text.len() as u32) }, self.errors)
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Token access
    // -----------------------------------------------------------------------------------------------------------------

    fn tok(&self) -> Token {
        let eof = Token { kind: T::Eof, range: TextRange::empty(self.text.len() as u32) };
        if self.aborted.is_some() {
            return eof;
        }
        self.toks.get(self.pos).copied().unwrap_or(eof)
    }

    fn kind(&self) -> T {
        self.tok().kind
    }

    fn nth(&self, n: usize) -> T {
        if self.aborted.is_some() {
            return T::Eof;
        }
        self.toks.get(self.pos + n).map_or(T::Eof, |t| t.kind)
    }

    fn prev_kind(&self) -> Option<T> {
        self.pos.checked_sub(1).and_then(|p| self.toks.get(p)).map(|t| t.kind)
    }

    fn start(&self) -> u32 {
        self.tok().range.start
    }

    fn bump(&mut self) -> TextRange {
        let t = self.tok();
        if t.kind != T::Eof {
            self.pos += 1;
            if !t.kind.is_synthetic() {
                self.last_end = t.range.end;
            }
        }
        t.range
    }

    fn eat(&mut self, k: T) -> Option<TextRange> {
        if self.kind() == k { Some(self.bump()) } else { None }
    }

    fn text_of(&self, t: Token) -> String {
        let s = self.text.get(t.range.as_usize()).unwrap_or("");
        let s = s.lines().next().unwrap_or("");
        let mut out: String = s.chars().take(MAX_QUOTED).collect();
        if s.chars().nth(MAX_QUOTED).is_some() {
            out.push('…');
        }
        out
    }

    fn ident_text(&self, t: Token) -> &str {
        self.text.get(t.range.as_usize()).unwrap_or("")
    }

    fn range_from(&self, start: u32) -> TextRange {
        TextRange::new(start, self.last_end.max(start))
    }

    /// HG `atLineStart`.
    fn at_line_start(&self) -> bool {
        self.stmt_start == Some(self.pos)
            || self.pos == 0
            || matches!(self.prev_kind(), Some(T::StatementBreak | T::Indent | T::Dedent))
    }

    /// HG `followsLineBreak`.
    fn follows_line_break(&self) -> bool {
        self.nl.get(self.pos).copied().unwrap_or(true)
            || self.pos == 0
            || matches!(self.prev_kind(), Some(T::StatementBreak | T::Indent | T::Dedent))
    }

    /// HG `atSameLine`.
    fn at_same_line(&self) -> bool {
        !matches!(self.kind(), T::StatementBreak | T::Indent | T::Dedent | T::Eof) && !self.follows_line_break()
    }

    /// HG `header_colon`: a `:` at the end of a logical line.
    fn at_header_colon(&self) -> bool {
        self.kind() == T::Colon && self.nth(1) == T::StatementBreak
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Errors, limits
    // -----------------------------------------------------------------------------------------------------------------

    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        if self.aborted.is_some() {
            return;
        }
        if self.errors.last().is_some_and(|e| e.range == range) {
            return;
        }
        self.errors.push(SyntaxError { range, message: message.into() });
    }

    fn error_here(&mut self, message: impl Into<String>) {
        self.error(TextRange::empty(self.last_end), message);
    }

    /// `", got 'x'"` for a real current token.
    fn got(&self) -> String {
        let t = self.tok();
        if t.kind.is_synthetic() { String::new() } else { format!(", got '{}'", self.text_of(t)) }
    }

    /// Grammar-Kit style `<what> expected, got 'x'`.
    fn expected(&mut self, what: &str) {
        let msg = format!("{what} expected{}", self.got());
        self.error_here(msg);
    }

    fn err_expr(&self) -> Expr {
        Expr::Error(ErrorNode { message: "<expression> expected".to_string(), range: TextRange::empty(self.last_end) })
    }

    fn abort(&mut self) {
        if self.aborted.is_none() {
            let at = self.start();
            self.errors.push(SyntaxError {
                range: TextRange::new(at, self.text.len() as u32),
                message: MSG_TOO_DEEP.to_string(),
            });
            self.aborted = Some(at);
        }
    }

    /// Runs `f` one recursion level deeper; `None` (and an abort) past the limits.
    fn guarded<R>(&mut self, f: impl FnOnce(&mut Self) -> Option<R>) -> Option<R> {
        self.nest += 1;
        self.tree += 1;
        let r = if self.nest > NEST_LIMIT || self.tree > TREE_LIMIT {
            self.abort();
            None
        } else {
            f(self)
        };
        self.nest -= 1;
        self.tree -= 1;
        r
    }

    /// One more link of a left-deep chain; false (and an abort) past the tree limit.
    fn chain_step(&mut self) -> bool {
        self.tree += 1;
        if self.tree > TREE_LIMIT {
            self.abort();
            return false;
        }
        true
    }

    /// Grammar-Kit `recoverWhile`: skips tokens until `stop`, as one error. `failed` = the item before was missing.
    fn recover(&mut self, failed: bool, what: &str, stop: Stop) {
        let first = self.tok();
        let mut end = None;
        while self.kind() != T::Eof && !stop(self) {
            end = Some(self.tok().range.end);
            self.bump();
        }
        match end {
            Some(e) => {
                let msg = if failed {
                    format!("{what} expected, got '{}'", self.text_of(first))
                } else {
                    format!("'{}' unexpected", self.text_of(first))
                };
                self.error(TextRange::new(first.range.start, e), msg);
            }
            None if failed => self.expected(what),
            None => {}
        }
    }

    /// Grammar-Kit `comma_tail`: true when another item follows (after a `,` or a missing one), false at the end
    /// of the list. A trailing `,` before `close` is consumed.
    fn comma_tail(&mut self, start: Stop, close: T) -> bool {
        if self.kind() == T::Comma {
            if self.nth(1) == close {
                self.bump();
                return false;
            }
            self.bump();
            return true;
        }
        if start(self) {
            self.error_here(MSG_EXPECTED_COMMA);
            return true;
        }
        false
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Statements
    // -----------------------------------------------------------------------------------------------------------------

    fn file(&mut self) -> Vec<Stmt> {
        let mut out = Vec::new();
        while self.kind() != T::Eof {
            self.item(&mut out);
        }
        out
    }

    /// `file_item` / `block_item`: one statement (or break) and the statement recovery.
    fn item(&mut self, out: &mut Vec<Stmt>) {
        let before = self.pos;
        self.statement_or_break(out);
        self.recover_statement(out);
        if self.pos == before && self.kind() != T::Eof {
            self.unexpected_token(out);
        }
    }

    /// `INDENT block_item* (DEDENT | <<eof>>)` after the indent.
    fn block_items(&mut self, out: &mut Vec<Stmt>) {
        while !matches!(self.kind(), T::Dedent | T::Eof) {
            self.item(out);
        }
        self.eat(T::Dedent);
    }

    fn statement_or_break(&mut self, out: &mut Vec<Stmt>) {
        match self.kind() {
            T::StatementBreak => {
                self.bump();
            }
            T::Keyword(Kw::If) => {
                if let Some(s) = self.guarded(|p| Some(p.if_stmt())) {
                    out.push(s);
                }
            }
            T::Keyword(Kw::For) => {
                if let Some(s) = self.guarded(|p| Some(p.for_stmt())) {
                    out.push(s);
                }
            }
            T::Keyword(Kw::Def) => {
                if let Some(s) = self.guarded(|p| Some(p.def_stmt())) {
                    out.push(s);
                }
            }
            T::Indent => {
                // HG unexpected_block: only the indent is an error; the block's statements stay in this list.
                let r = self.bump();
                self.error(r, MSG_UNEXPECTED_INDENT);
                out.push(Stmt::Error(ErrorNode { message: MSG_UNEXPECTED_INDENT.to_string(), range: r }));
                self.guarded(|p| {
                    p.block_items(out);
                    Some(())
                });
            }
            T::Eof => {}
            k if can_start_simple(k) => self.simple_line(out),
            _ => self.unexpected_token(out),
        }
    }

    /// HG `unexpectedStatementToken`.
    fn unexpected_token(&mut self, out: &mut Vec<Stmt>) {
        let t = self.tok();
        if t.kind == T::Eof {
            return;
        }
        self.bump();
        let message = if t.kind == T::InconsistentDedent {
            MSG_INCONSISTENT_DEDENT.to_string()
        } else {
            statement_expected_found(t.kind)
        };
        self.error(t.range, message.clone());
        out.push(Stmt::Error(ErrorNode { message, range: t.range }));
        if is_no_statement_start(t.kind) {
            self.stmt_start = Some(self.pos);
        }
    }

    /// HG `statement_recover ::= !(<<atLineStart>> | STATEMENT_BREAK | DEDENT | ';')`.
    fn recover_statement(&mut self, out: &mut Vec<Stmt>) {
        let start_pos = self.pos;
        let first = self.tok();
        let mut end = None;
        while !matches!(self.kind(), T::Eof | T::StatementBreak | T::Dedent | T::Semicolon) && !self.at_line_start() {
            end = Some(self.tok().range.end);
            self.bump();
        }
        let expected = self.expected.take();
        if let Some(end) = end {
            let message = match expected {
                Some((p, m)) if p == start_pos => m,
                _ => format!("'{}' unexpected", self.text_of(first)),
            };
            let range = TextRange::new(first.range.start, end);
            self.error(range, message.clone());
            out.push(Stmt::Error(ErrorNode { message, range }));
        }
    }

    fn simple_line(&mut self, out: &mut Vec<Stmt>) {
        // `simple_statement (';' simple_statement)* (';' STATEMENT_BREAK?)?`
        while let Some(s) = self.simple_statement() {
            out.push(s);
            if self.kind() != T::Semicolon || !self.at_same_line() {
                break;
            }
            self.bump();
            let k = self.kind();
            if can_start_simple(k) {
                continue;
            }
            if k == T::StatementBreak {
                self.bump();
            } else if !matches!(k, T::Eof | T::Dedent | T::Semicolon) {
                let msg = format!("<statement> or end of statement expected{}", self.got());
                self.expected = Some((self.pos, msg));
            }
            break;
        }
    }

    fn simple_statement(&mut self) -> Option<Stmt> {
        let start = self.start();
        let k = self.kind();
        let simple = |p: &mut Self, f: fn(TextRange) -> Stmt| {
            p.bump();
            let r = p.range_from(start);
            p.statement_end();
            Some(f(r))
        };
        match k {
            T::Keyword(Kw::Pass) => simple(self, Stmt::Pass),
            T::Keyword(Kw::Break) => simple(self, Stmt::Break),
            T::Keyword(Kw::Continue) => simple(self, Stmt::Continue),
            T::Keyword(Kw::Return) => {
                self.bump();
                let value = if is_expr_start(self.kind()) { self.expression() } else { None };
                let range = self.range_from(start);
                self.statement_end();
                Some(Stmt::Return(ReturnStmt { value, range }))
            }
            T::Keyword(Kw::Load) => Some(self.load_stmt()),
            T::Ident if self.ident_text(self.tok()) == "type" && self.nth(1) == T::Ident => Some(self.type_alias()),
            k if is_expr_start(k) => self.expression_statement(),
            _ => None,
        }
    }

    /// HG `statementEnd`.
    fn statement_end(&mut self) {
        let k = self.kind();
        match k {
            T::StatementBreak => {
                self.bump();
            }
            T::Semicolon | T::Eof => {}
            _ if is_no_statement_start(k) || (lexer::is_compound_keyword(k) && !self.follows_line_break()) => {
                let first = self.tok();
                let mut end = first.range.end;
                while !matches!(self.kind(), T::Eof | T::StatementBreak | T::Semicolon) {
                    end = self.tok().range.end;
                    self.bump();
                }
                self.error(TextRange::new(first.range.start, end), MSG_END_OF_STATEMENT);
                self.eat(T::StatementBreak);
            }
            _ => {
                self.error_here(MSG_END_OF_STATEMENT);
                self.stmt_start = Some(self.pos);
            }
        }
    }

    fn expression_or_expected(&mut self) -> Option<Expr> {
        let e = if is_expr_start(self.kind()) { self.expression() } else { None };
        if e.is_none() {
            self.expected("<expression>");
        }
        e
    }

    fn single_or_expected(&mut self) -> Option<Expr> {
        let e = self.single_expression();
        if e.is_none() {
            self.expected("<expression>");
        }
        e
    }

    fn expression_statement(&mut self) -> Option<Stmt> {
        let start = self.start();
        let lhs = self.expression()?;
        let aug = |p: &mut Self, target: Expr, ty: Option<Expr>| {
            let op = p.bump();
            let value = p.expression_or_expected();
            Stmt::AugAssign(AugAssignStmt { target, op, value, range: p.range_from(start), ty })
        };
        let stmt = match self.kind() {
            T::Colon => {
                self.bump();
                // The annotation is present syntactically even when its type is missing.
                let ty = self.single_or_expected().unwrap_or_else(|| self.err_expr());
                match self.kind() {
                    T::Op(Op::Assign) => {
                        self.bump();
                        let value = self.expression_or_expected();
                        let range = self.range_from(start);
                        Stmt::Assign(AssignStmt { targets: vec![lhs], ty: Some(ty), value, range })
                    }
                    T::Op(o) if o.is_aug_assign() => aug(self, lhs, Some(ty)),
                    _ => {
                        let range = self.range_from(start);
                        match lhs {
                            Expr::Ident(name) => Stmt::TypeDecl(TypeDeclStmt { name, ty, range }),
                            other => {
                                Stmt::Assign(AssignStmt { targets: vec![other], ty: Some(ty), value: None, range })
                            }
                        }
                    }
                }
            }
            T::Op(Op::Assign) => {
                self.bump();
                let value = self.expression_or_expected();
                Stmt::Assign(AssignStmt { targets: vec![lhs], ty: None, value, range: self.range_from(start) })
            }
            T::Op(o) if o.is_aug_assign() => aug(self, lhs, None),
            _ => {
                let range = self.range_from(start);
                Stmt::Expr(ExprStmt { expr: lhs, range })
            }
        };
        self.statement_end();
        Some(stmt)
    }

    fn type_alias(&mut self) -> Stmt {
        let start = self.start();
        self.bump(); // soft keyword `type`
        let name = self.ident();
        let params = if self.kind() == T::LBracket { self.type_params() } else { Vec::new() };
        let value = if self.eat(T::Op(Op::Assign)).is_some() {
            self.single_or_expected()
        } else {
            self.expected("'='");
            self.single_expression()
        };
        let range = self.range_from(start);
        self.statement_end();
        Stmt::TypeAlias(TypeAliasStmt { name, params, value, range })
    }

    fn load_stmt(&mut self) -> Stmt {
        let start = self.start();
        self.bump();
        if self.eat(T::LParen).is_none() {
            self.expected("'('");
        }
        let mut module = None;
        let mut symbols = Vec::new();
        let load_value_start: Stop =
            |p| p.kind() == T::String || (p.kind() == T::Ident && p.nth(1) == T::Op(Op::Assign));
        let load_recover: Stop = |p| {
            let k = p.kind();
            k == T::Comma
                || k.is_open_bracket()
                || k.is_close_bracket()
                || k == T::StatementBreak
                || k == T::String
                || (k == T::Ident && p.nth(1) == T::Op(Op::Assign))
        };
        if self.kind() != T::RParen {
            if self.kind() == T::String {
                module = Some(self.str_lit());
            }
            self.recover(module.is_none(), "<string>", load_recover);
            while self.comma_tail(load_value_start, T::RParen) {
                let ok = match self.kind() {
                    T::Ident if self.nth(1) == T::Op(Op::Assign) => {
                        let local = self.ident();
                        self.bump();
                        if self.kind() == T::String {
                            let name = self.str_lit();
                            symbols.push(LoadSymbol { local: Some(local), name });
                            true
                        } else {
                            false
                        }
                    }
                    T::String => {
                        let name = self.str_lit();
                        symbols.push(LoadSymbol { local: None, name });
                        true
                    }
                    _ => false,
                };
                self.recover(!ok, "<string>", load_recover);
            }
        }
        if self.eat(T::RParen).is_none() {
            self.expected("')'");
        }
        let range = self.range_from(start);
        self.statement_end();
        Stmt::Load(LoadStmt { module, symbols, range })
    }

    fn if_stmt(&mut self) -> Stmt {
        let start = self.start();
        self.bump();
        let cond = self.single_or_expected();
        let (_, then) = self.colon_suite();
        let mut elifs = Vec::new();
        while self.kind() == T::Keyword(Kw::Elif) {
            self.bump();
            let c = self.single_or_expected();
            let (_, body) = self.colon_suite();
            elifs.push((c, body));
        }
        let else_ = if self.eat(T::Keyword(Kw::Else)).is_some() { Some(self.colon_suite().1) } else { None };
        Stmt::If(IfStmt { cond, then, elifs, else_, range: self.range_from(start) })
    }

    fn for_stmt(&mut self) -> Stmt {
        let start = self.start();
        self.bump();
        let target = self.loop_targets();
        if target.is_none() {
            self.expected("<expression>");
        }
        if self.eat(T::Keyword(Kw::In)).is_none() {
            self.expected("in");
        }
        let iter = self.expression_or_expected();
        let (_, body) = self.colon_suite();
        Stmt::For(ForStmt { target, iter, body, range: self.range_from(start) })
    }

    fn def_stmt(&mut self) -> Stmt {
        let start = self.start();
        self.bump();
        let name = if self.kind() == T::Ident {
            self.ident()
        } else {
            self.expected("identifier");
            Ident { name: String::new(), range: TextRange::empty(self.last_end) }
        };
        let type_params = if self.kind() == T::LBracket { self.type_params() } else { Vec::new() };
        let params = if self.kind() == T::LParen {
            self.guarded(|p| Some(p.param_list())).unwrap_or_default()
        } else {
            self.expected("'('");
            Vec::new()
        };
        let ret = if self.eat(T::Arrow).is_some() { self.single_or_expected() } else { None };
        let (colon, body) = self.colon_suite();
        Stmt::Def(DefStmt { name, type_params, params, ret, body, colon, range: self.range_from(start) })
    }

    /// HG `colon_suite ::= <<expectColon>> suite`.
    fn colon_suite(&mut self) -> (Option<TextRange>, Vec<Stmt>) {
        let colon = match self.kind() {
            T::Colon => Some(self.bump()),
            T::StatementBreak | T::Eof => {
                self.error_here(MSG_EXPECTED_COLON);
                None
            }
            _ => {
                let first = self.tok();
                let mut end = first.range.end;
                while !matches!(self.kind(), T::Eof | T::Colon | T::StatementBreak | T::Dedent) {
                    end = self.tok().range.end;
                    self.bump();
                }
                let colon = self.eat(T::Colon);
                if let Some(c) = colon {
                    end = c.end;
                }
                self.error(TextRange::new(first.range.start, end), MSG_EXPECTED_COLON);
                colon
            }
        };
        let mut body = Vec::new();
        if self.kind() == T::StatementBreak {
            self.bump();
            if self.eat(T::Indent).is_some() {
                self.guarded(|p| {
                    p.block_items(&mut body);
                    Some(())
                });
            } else {
                self.error_here(MSG_INDENT_EXPECTED);
            }
        } else {
            self.inline_statements(&mut body);
        }
        (colon, body)
    }

    /// HG `inline_statement_list`.
    fn inline_statements(&mut self, body: &mut Vec<Stmt>) {
        if can_start_simple(self.kind()) {
            self.simple_line(body);
        } else {
            self.statement_expected();
            if !can_start_simple(self.kind()) {
                return;
            }
            self.simple_line(body);
        }
        while self.at_same_line() {
            if can_start_simple(self.kind()) {
                self.simple_line(body);
            } else {
                self.unexpected_token(body);
            }
        }
    }

    /// HG `statementExpected`.
    fn statement_expected(&mut self) {
        let t = self.tok();
        if is_no_statement_start(t.kind) {
            self.bump();
            self.error(t.range, statement_expected_found(t.kind));
        } else if t.kind == T::Eof {
            self.error_here(MSG_INDENT_EXPECTED);
        } else {
            self.error_here(statement_expected_found(t.kind));
        }
        self.stmt_start = Some(self.pos);
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Parameters
    // -----------------------------------------------------------------------------------------------------------------

    fn param_recover(p: &Parser<'_>) -> bool {
        let k = p.kind();
        k == T::Comma
            || k.is_open_bracket()
            || k.is_close_bracket()
            || k == T::Colon
            || k == T::StatementBreak
            || is_param_start(k)
    }

    fn param_list(&mut self) -> Vec<Param> {
        self.bump(); // (
        let mut params = Vec::new();
        if self.kind() != T::RParen {
            loop {
                let p = self.param(false);
                let failed = p.is_none();
                params.extend(p);
                self.recover(failed, "<parameter>", Self::param_recover);
                if !self.comma_tail(|p| is_param_start(p.kind()), T::RParen) {
                    break;
                }
            }
        }
        if self.eat(T::RParen).is_none() {
            self.expected("')'");
        }
        params
    }

    fn annotation(&mut self, lambda: bool) -> Option<Expr> {
        if lambda || self.kind() != T::Colon || self.at_header_colon() {
            return None;
        }
        self.bump();
        self.single_or_expected()
    }

    fn param(&mut self, lambda: bool) -> Option<Param> {
        let start = self.start();
        let (kind, name, ty, default) = match self.kind() {
            T::Op(Op::Star) => {
                self.bump();
                if self.kind() == T::Ident {
                    let name = self.ident();
                    let ty = self.annotation(lambda);
                    (ParamKind::Varargs, Some(name), ty, None)
                } else {
                    (ParamKind::KwOnlyMarker, None, None, None)
                }
            }
            T::Op(Op::StarStar) => {
                self.bump();
                let name = if self.kind() == T::Ident {
                    Some(self.ident())
                } else {
                    self.expected("identifier");
                    None
                };
                let ty = if name.is_some() { self.annotation(lambda) } else { None };
                (ParamKind::Kwargs, name, ty, None)
            }
            T::Ident => {
                let name = self.ident();
                let ty = self.annotation(lambda);
                if self.eat(T::Op(Op::Assign)).is_some() {
                    let default = self.single_or_expected();
                    (ParamKind::Optional, Some(name), ty, default)
                } else {
                    (ParamKind::Mandatory, Some(name), ty, None)
                }
            }
            _ => return None,
        };
        Some(Param { kind, name, ty, default, range: self.range_from(start) })
    }

    fn type_params(&mut self) -> Vec<Ident> {
        self.bump(); // [
        let mut out = Vec::new();
        let recover: Stop = |p| {
            let k = p.kind();
            k == T::Comma
                || k.is_open_bracket()
                || k.is_close_bracket()
                || matches!(k, T::Op(Op::Assign) | T::Colon | T::StatementBreak | T::Ident)
        };
        loop {
            let ok = self.kind() == T::Ident;
            if ok {
                out.push(self.ident());
            }
            self.recover(!ok, "<type parameter>", recover);
            if !self.comma_tail(|p| p.kind() == T::Ident, T::RBracket) {
                break;
            }
        }
        if self.eat(T::RBracket).is_none() {
            self.expected("']'");
        }
        out
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Expressions
    // -----------------------------------------------------------------------------------------------------------------

    /// `single_expression (',' …)*` — a bare tuple is allowed.
    fn expression(&mut self) -> Option<Expr> {
        let first = self.single_expression()?;
        if self.kind() != T::Comma {
            return Some(first);
        }
        let start = first.range().start;
        let mut elems = vec![first];
        while self.kind() == T::Comma {
            self.bump();
            if !is_expr_start(self.kind()) {
                break;
            }
            match self.single_expression() {
                Some(e) => elems.push(e),
                None => break,
            }
        }
        Some(Expr::Tuple(TupleExpr { elems, range: self.range_from(start) }))
    }

    fn single_expression(&mut self) -> Option<Expr> {
        if !is_expr_start(self.kind()) {
            return None;
        }
        self.guarded(|p| if p.kind() == T::Keyword(Kw::Lambda) { Some(p.lambda()) } else { p.conditional() })
    }

    fn conditional(&mut self) -> Option<Expr> {
        let then = self.or_level()?;
        if self.kind() != T::Keyword(Kw::If) {
            return Some(then);
        }
        let start = then.range().start;
        self.bump();
        let cond = self.or_level();
        if cond.is_none() {
            self.expected("<expression>");
        }
        let else_ = if self.eat(T::Keyword(Kw::Else)).is_some() {
            self.single_or_expected()
        } else {
            self.expected("else");
            None
        };
        Some(Expr::Cond(CondExpr {
            then: Box::new(then),
            cond: cond.map(Box::new),
            else_: else_.map(Box::new),
            range: self.range_from(start),
        }))
    }

    /// A left-associative chain `lhs (op next)*`.
    fn chain(
        &mut self,
        mut lhs: Expr,
        next: fn(&mut Self) -> Option<Expr>,
        op_of: fn(&Self) -> Option<(BinOp, usize)>,
    ) -> Expr {
        let base = self.tree;
        while let Some((op, ntok)) = op_of(self) {
            if !self.chain_step() {
                break;
            }
            let op_start = self.start();
            for _ in 0..ntok {
                self.bump();
            }
            let op_range = self.range_from(op_start);
            let rhs = next(self);
            if rhs.is_none() {
                self.expected("<expression>");
            }
            let range = self.range_from(lhs.range().start);
            lhs = Expr::Binary(BinaryExpr { op, op_range, lhs: Box::new(lhs), rhs: rhs.map(Box::new), range });
        }
        self.tree = base;
        lhs
    }

    fn or_level(&mut self) -> Option<Expr> {
        let lhs = self.and_level()?;
        Some(self.chain(lhs, Self::and_level, |p| (p.kind() == T::Keyword(Kw::Or)).then_some((BinOp::Or, 1))))
    }

    fn and_level(&mut self) -> Option<Expr> {
        let lhs = self.not_level()?;
        Some(self.chain(lhs, Self::not_level, |p| (p.kind() == T::Keyword(Kw::And)).then_some((BinOp::And, 1))))
    }

    fn not_level(&mut self) -> Option<Expr> {
        if self.kind() != T::Keyword(Kw::Not) {
            return self.comparison_level();
        }
        self.guarded(|p| {
            let start = p.start();
            let op_range = p.bump();
            let operand = p.not_level();
            if operand.is_none() {
                p.expected("<expression>");
            }
            Some(Expr::Unary(UnaryExpr {
                op: UnaryOp::Not,
                op_range,
                operand: operand.map(Box::new),
                range: p.range_from(start),
            }))
        })
    }

    fn comparison_level(&mut self) -> Option<Expr> {
        let lhs = self.starred_operand()?;
        Some(self.chain(lhs, Self::bitwise_or, |p| {
            Some(match p.kind() {
                T::Op(Op::EqEq) => (BinOp::Eq, 1),
                T::Op(Op::NotEq) => (BinOp::NotEq, 1),
                T::Op(Op::Le) => (BinOp::Le, 1),
                T::Op(Op::Ge) => (BinOp::Ge, 1),
                T::Op(Op::Lt) => (BinOp::Lt, 1),
                T::Op(Op::Gt) => (BinOp::Gt, 1),
                T::Keyword(Kw::In) => (BinOp::In, 1),
                T::Keyword(Kw::Not) if p.nth(1) == T::Keyword(Kw::In) => (BinOp::NotIn, 2),
                _ => return None,
            })
        }))
    }

    fn starred_operand(&mut self) -> Option<Expr> {
        if self.kind() != T::Op(Op::Star) {
            return self.bitwise_or();
        }
        self.guarded(|p| {
            let start = p.start();
            p.bump();
            let e = p.bitwise_or();
            if e.is_none() {
                p.expected("<expression>");
            }
            Some(Expr::Star(StarExpr { expr: e.map(Box::new), range: p.range_from(start) }))
        })
    }

    fn bitwise_or(&mut self) -> Option<Expr> {
        let lhs = self.bitwise_xor()?;
        Some(self.chain(lhs, Self::bitwise_xor, |p| (p.kind() == T::Op(Op::Pipe)).then_some((BinOp::BitOr, 1))))
    }

    fn bitwise_xor(&mut self) -> Option<Expr> {
        let lhs = self.bitwise_and()?;
        Some(self.chain(lhs, Self::bitwise_and, |p| (p.kind() == T::Op(Op::Caret)).then_some((BinOp::BitXor, 1))))
    }

    fn bitwise_and(&mut self) -> Option<Expr> {
        let lhs = self.shift()?;
        Some(self.chain(lhs, Self::shift, |p| (p.kind() == T::Op(Op::Amp)).then_some((BinOp::BitAnd, 1))))
    }

    fn shift(&mut self) -> Option<Expr> {
        let lhs = self.additive()?;
        Some(self.chain(lhs, Self::additive, |p| match p.kind() {
            T::Op(Op::Shl) => Some((BinOp::Shl, 1)),
            T::Op(Op::Shr) => Some((BinOp::Shr, 1)),
            _ => None,
        }))
    }

    fn additive(&mut self) -> Option<Expr> {
        let lhs = self.multiplicative()?;
        Some(self.chain(lhs, Self::multiplicative, |p| match p.kind() {
            T::Op(Op::Plus) => Some((BinOp::Add, 1)),
            T::Op(Op::Minus) => Some((BinOp::Sub, 1)),
            _ => None,
        }))
    }

    fn multiplicative(&mut self) -> Option<Expr> {
        let lhs = self.unary()?;
        Some(self.chain(lhs, Self::unary, |p| match p.kind() {
            T::Op(Op::Star) => Some((BinOp::Mul, 1)),
            T::Op(Op::SlashSlash) => Some((BinOp::FloorDiv, 1)),
            T::Op(Op::Slash) => Some((BinOp::Div, 1)),
            T::Op(Op::Percent) => Some((BinOp::Mod, 1)),
            _ => None,
        }))
    }

    fn unary(&mut self) -> Option<Expr> {
        let op = match self.kind() {
            T::Op(Op::Plus) => UnaryOp::Pos,
            T::Op(Op::Minus) => UnaryOp::Neg,
            T::Op(Op::Tilde) => UnaryOp::Invert,
            _ => return self.power(),
        };
        self.guarded(|p| {
            let start = p.start();
            let op_range = p.bump();
            let operand = p.unary();
            if operand.is_none() {
                p.expected("<expression>");
            }
            Some(Expr::Unary(UnaryExpr { op, op_range, operand: operand.map(Box::new), range: p.range_from(start) }))
        })
    }

    fn power(&mut self) -> Option<Expr> {
        let lhs = self.member()?;
        if self.kind() != T::Op(Op::StarStar) {
            return Some(lhs);
        }
        let op_range = self.bump();
        // `**` is right-associative: the recursion goes through the guard.
        let rhs = self.guarded(Self::unary);
        if rhs.is_none() {
            self.expected("<expression>");
        }
        let range = self.range_from(lhs.range().start);
        Some(Expr::Binary(BinaryExpr { op: BinOp::Pow, op_range, lhs: Box::new(lhs), rhs: rhs.map(Box::new), range }))
    }

    fn member(&mut self) -> Option<Expr> {
        let mut e = self.primary()?;
        let base = self.tree;
        loop {
            match self.kind() {
                T::Dot => {
                    if !self.chain_step() {
                        break;
                    }
                    self.bump();
                    let name = if self.kind() == T::Ident {
                        Some(self.ident())
                    } else {
                        self.expected("identifier");
                        None
                    };
                    let range = self.range_from(e.range().start);
                    e = Expr::Dot(DotExpr { object: Box::new(e), name, range });
                }
                T::LParen => {
                    if !self.chain_step() {
                        break;
                    }
                    let callee = e;
                    match self.guarded(|p| Some(p.call(callee))) {
                        Some(c) => e = c,
                        None => {
                            self.tree = base;
                            return None;
                        }
                    }
                }
                T::LBracket => {
                    if !self.chain_step() {
                        break;
                    }
                    let object = e;
                    match self.guarded(|p| Some(p.subscription(object))) {
                        Some(c) => e = c,
                        None => {
                            self.tree = base;
                            return None;
                        }
                    }
                }
                _ => break,
            }
        }
        self.tree = base;
        Some(e)
    }

    fn call(&mut self, callee: Expr) -> Expr {
        let lparen = self.bump();
        let mut args = Vec::new();
        let recover: Stop = |p| {
            let k = p.kind();
            k == T::Comma
                || k.is_close_bracket()
                || p.at_header_colon()
                || k == T::StatementBreak
                || is_double_star_start(k)
        };
        if self.kind() != T::RParen {
            loop {
                let a = self.arg();
                let failed = a.is_none();
                args.extend(a);
                self.recover(failed, "<argument>", recover);
                if !self.comma_tail(|p| is_double_star_start(p.kind()), T::RParen) {
                    break;
                }
            }
        }
        let rparen = self.eat(T::RParen);
        if rparen.is_none() {
            self.expected("')'");
        }
        let range = self.range_from(callee.range().start);
        Expr::Call(CallExpr { callee: Box::new(callee), args, lparen, rparen, range })
    }

    fn arg(&mut self) -> Option<Arg> {
        let start = self.start();
        match self.kind() {
            T::Op(op @ (Op::Star | Op::StarStar)) => {
                self.bump();
                let v = self.single_or_expected().unwrap_or_else(|| self.err_expr());
                let range = self.range_from(start);
                Some(if op == Op::Star { Arg::Star(v, range) } else { Arg::StarStar(v, range) })
            }
            T::Ident if self.nth(1) == T::Op(Op::Assign) => {
                let name = self.ident();
                self.bump();
                let value = self.single_or_expected().unwrap_or_else(|| self.err_expr());
                Some(Arg::Named { name, value, range: self.range_from(start) })
            }
            k if is_expr_start(k) => self.single_expression().map(Arg::Positional),
            _ => None,
        }
    }

    fn subscription(&mut self, object: Expr) -> Expr {
        self.bump(); // [
        let first = if is_expr_start(self.kind()) { self.expression() } else { None };
        let mut slice = None;
        if self.kind() == T::Colon {
            self.bump();
            let stop = self.single_expression();
            let step = if self.eat(T::Colon).is_some() { self.single_expression() } else { None };
            slice = Some((stop, step));
        }
        let failed = first.is_none() && slice.is_none();
        self.recover(failed, "<expression>", |p| {
            p.kind() == T::RBracket || p.at_header_colon() || p.kind() == T::StatementBreak
        });
        if self.eat(T::RBracket).is_none() {
            self.expected("']'");
        }
        let range = self.range_from(object.range().start);
        match slice {
            Some((stop, step)) => Expr::Slice(SliceExpr {
                object: Box::new(object),
                start: first.map(Box::new),
                stop: stop.map(Box::new),
                step: step.map(Box::new),
                range,
            }),
            None => Expr::Index(IndexExpr { object: Box::new(object), index: first.map(Box::new), range }),
        }
    }

    fn lambda(&mut self) -> Expr {
        let start = self.start();
        self.bump();
        let mut params = Vec::new();
        if self.kind() != T::Colon {
            loop {
                let p = self.param(true);
                let failed = p.is_none();
                params.extend(p);
                self.recover(failed, "<parameter>", Self::param_recover);
                if !self.comma_tail(|p| is_param_start(p.kind()), T::Colon) {
                    break;
                }
            }
        }
        if self.eat(T::Colon).is_none() {
            self.expected("':'");
        }
        let body = self.single_or_expected();
        Expr::Lambda(LambdaExpr { params, body: body.map(Box::new), range: self.range_from(start) })
    }

    fn loop_targets(&mut self) -> Option<Expr> {
        if !is_operand_start(self.kind()) {
            return None;
        }
        let first = self.starred_operand()?;
        if self.kind() != T::Comma {
            return Some(first);
        }
        let start = first.range().start;
        let mut elems = vec![first];
        while self.kind() == T::Comma {
            self.bump();
            if !is_operand_start(self.kind()) {
                break;
            }
            match self.starred_operand() {
                Some(e) => elems.push(e),
                None => break,
            }
        }
        Some(Expr::Tuple(TupleExpr { elems, range: self.range_from(start) }))
    }

    fn comp_clauses(&mut self) -> Vec<CompClause> {
        let mut clauses = Vec::new();
        while self.kind() == T::Keyword(Kw::For) {
            let start = self.start();
            self.bump();
            let target = self.loop_targets();
            if target.is_none() {
                self.expected("<expression>");
            }
            if self.eat(T::Keyword(Kw::In)).is_none() {
                self.expected("in");
            }
            let iter = self.or_level();
            if iter.is_none() {
                self.expected("<expression>");
            }
            clauses.push(CompClause::For { target, iter, range: self.range_from(start) });
            while self.kind() == T::Keyword(Kw::If) {
                let start = self.start();
                self.bump();
                let cond =
                    if self.kind() == T::Keyword(Kw::Lambda) { self.single_expression() } else { self.or_level() };
                if cond.is_none() {
                    self.expected("<expression>");
                }
                clauses.push(CompClause::If { cond, range: self.range_from(start) });
            }
        }
        clauses
    }

    fn comprehension_recover(&mut self) {
        self.recover(false, "", |p| {
            p.kind().is_close_bracket() || p.at_header_colon() || p.kind() == T::StatementBreak
        });
    }

    fn primary(&mut self) -> Option<Expr> {
        let t = self.tok();
        let lit = |p: &mut Self| {
            let text = p.ident_text(t).to_string();
            p.bump();
            Literal { text, range: t.range }
        };
        Some(match t.kind {
            T::Ident => Expr::Ident(self.ident()),
            T::Int => Expr::Int(lit(self)),
            T::Float => Expr::Float(lit(self)),
            T::Keyword(Kw::True | Kw::False) => Expr::Bool(lit(self)),
            T::Keyword(Kw::None) => Expr::None_(self.bump()),
            T::Ellipsis => Expr::Ellipsis(self.bump()),
            T::String => Expr::Str(self.str_lit()),
            T::Bytes => Expr::Bytes(self.str_lit()),
            T::LParen => return self.guarded(|p| Some(p.paren())),
            T::LBracket => return self.guarded(|p| Some(p.list())),
            T::LBrace => return self.guarded(|p| Some(p.dict())),
            _ => return None,
        })
    }

    fn paren(&mut self) -> Expr {
        let start = self.start();
        self.bump();
        if self.kind() == T::RParen {
            self.bump();
            return Expr::Tuple(TupleExpr { elems: Vec::new(), range: self.range_from(start) });
        }
        let inner = if is_expr_start(self.kind()) { self.expression() } else { None };
        let mut clauses = None;
        if self.kind() == T::Keyword(Kw::For) && inner.is_some() {
            clauses = Some(self.comp_clauses());
        }
        self.recover(inner.is_none(), "<expression>", |p| {
            p.kind() == T::RParen || p.at_header_colon() || p.kind() == T::StatementBreak
        });
        if self.eat(T::RParen).is_none() {
            self.expected("')'");
        }
        let range = self.range_from(start);
        match clauses {
            Some(clauses) => Expr::Generator(Comp { element: inner.map(Box::new), value: None, clauses, range }),
            None => Expr::Paren(Box::new(inner.unwrap_or_else(|| self.err_expr())), range),
        }
    }

    fn list(&mut self) -> Expr {
        let start = self.start();
        self.bump();
        let mut elems = Vec::new();
        if self.kind() != T::RBracket {
            let recover: Stop = |p| {
                let k = p.kind();
                k == T::Comma
                    || k.is_close_bracket()
                    || k == T::Keyword(Kw::For)
                    || p.at_header_colon()
                    || k == T::StatementBreak
                    || is_expr_start(k)
            };
            let first = self.single_expression();
            let failed = first.is_none();
            self.recover(failed, "<expression>", recover);
            if self.kind() == T::Keyword(Kw::For)
                && let Some(element) = first
            {
                let clauses = self.comp_clauses();
                self.comprehension_recover();
                if self.eat(T::RBracket).is_none() {
                    self.expected("']'");
                }
                let range = self.range_from(start);
                return Expr::ListComp(Comp { element: Some(Box::new(element)), value: None, clauses, range });
            }
            elems.extend(first);
            while self.comma_tail(|p| is_expr_start(p.kind()), T::RBracket) {
                let e = self.single_expression();
                let failed = e.is_none();
                elems.extend(e);
                self.recover(failed, "<expression>", recover);
            }
        }
        if self.eat(T::RBracket).is_none() {
            self.expected("']'");
        }
        Expr::List(ListExpr { elems, range: self.range_from(start) })
    }

    fn dict(&mut self) -> Expr {
        let start = self.start();
        self.bump();
        let mut entries = Vec::new();
        if self.kind() != T::RBrace {
            let recover: Stop = |p| {
                let k = p.kind();
                k == T::Comma
                    || k.is_close_bracket()
                    || k == T::Keyword(Kw::For)
                    || p.at_header_colon()
                    || k == T::StatementBreak
                    || is_double_star_start(k)
            };
            let mut first = self.dict_entry();
            let failed = first.is_none();
            self.recover(failed, "<dict entry>", recover);
            if self.kind() == T::Keyword(Kw::For)
                && first.as_ref().is_some_and(|e| !e.double_star)
                && let Some(entry) = first.take()
            {
                let clauses = self.comp_clauses();
                self.comprehension_recover();
                if self.eat(T::RBrace).is_none() {
                    self.expected("'}'");
                }
                let range = self.range_from(start);
                return Expr::DictComp(Comp {
                    element: Some(Box::new(entry.key)),
                    value: entry.value.map(Box::new),
                    clauses,
                    range,
                });
            }
            entries.extend(first);
            while self.comma_tail(|p| is_double_star_start(p.kind()), T::RBrace) {
                let e = self.dict_entry();
                let failed = e.is_none();
                entries.extend(e);
                self.recover(failed, "<dict entry>", recover);
            }
        }
        if self.eat(T::RBrace).is_none() {
            self.expected("'}'");
        }
        Expr::Dict(DictExpr { entries, range: self.range_from(start) })
    }

    fn dict_entry(&mut self) -> Option<DictEntry> {
        let start = self.start();
        if self.kind() == T::Op(Op::StarStar) {
            self.bump();
            let key = self.bitwise_or();
            if key.is_none() {
                self.expected("<expression>");
            }
            let key = key.unwrap_or_else(|| self.err_expr());
            return Some(DictEntry { key, value: None, range: self.range_from(start), double_star: true });
        }
        let key = self.single_expression()?;
        let value = if self.eat(T::Colon).is_some() {
            self.single_or_expected()
        } else {
            self.expected("':'");
            self.single_expression()
        };
        Some(DictEntry { key, value, range: self.range_from(start), double_star: false })
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Leaves
    // -----------------------------------------------------------------------------------------------------------------

    fn ident(&mut self) -> Ident {
        let t = self.tok();
        let name = self.ident_text(t).to_string();
        self.bump();
        Ident { name, range: t.range }
    }

    fn str_lit(&mut self) -> StrLit {
        let t = self.tok();
        self.bump();
        match lexer::string_info(self.text, &t) {
            Some(info) => StrLit {
                value: lexer::unescape(self.text, &info),
                raw: info.raw,
                triple: info.triple,
                terminated: info.terminated,
                range: t.range,
                content_range: info.content,
            },
            None => StrLit { range: t.range, content_range: t.range, ..StrLit::default() },
        }
    }
}
