#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Starlark syntax (docs/DESIGN.md §2.4.2, WP1): lossless lexer, logical (indent) token stream, error-tolerant
//! recursive-descent parser, owned AST, query helpers, lexical highlights, outline, folding and selection ranges.
//!
//! Port of `HG/intellij.bazel.languages/src/org/jetbrains/bazel/languages/starlark/{lexer,parser,psi}` semantics.

use gd_core::TextRange;

/// Kind of a Starlark file, by file name (HG `BazelFileType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Build,
    Module,
    Workspace,
    Repo,
    Vendor,
    /// `.bzl`, `.star`, `WORKSPACE.bzlmod`, `*.bzl.template`.
    Extension,
}

/// Exact map of HG `BazelFileType`; `*.MODULE.bazel` (Bazel ≥ 7.2 `include()` segments) → [`FileKind::Module`].
pub fn file_kind(file_name: &str) -> FileKind {
    todo!()
}

pub mod lexer {
    use gd_core::TextRange;

    /// Token kinds of the physical (lossless) and logical streams.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum TokenKind {
        Ident,
        Int,
        Float,
        String,
        Bytes,
        Comment,
        Keyword(Kw),
        ReservedKeyword(Kw),
        Op(Op),
        LParen,
        RParen,
        LBracket,
        RBracket,
        LBrace,
        RBrace,
        Comma,
        Colon,
        Semicolon,
        Dot,
        Arrow,
        Ellipsis,
        LineContinuation,
        Newline,
        Whitespace,
        BadChar,
        // synthetic (logical stream only):
        Indent,
        Dedent,
        InconsistentDedent,
        StatementBreak,
        Eof,
    }

    /// Keywords; the ones after `False` are reserved (lexed as [`TokenKind::ReservedKeyword`]).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Kw {
        And,
        Break,
        Continue,
        Def,
        Elif,
        Else,
        For,
        If,
        In,
        Lambda,
        Load,
        Not,
        Or,
        Pass,
        Return,
        None,
        True,
        False,
        // reserved:
        As,
        Assert,
        Async,
        Await,
        Class,
        Del,
        Except,
        Finally,
        From,
        Global,
        Import,
        Is,
        Nonlocal,
        Raise,
        Try,
        While,
        With,
        Yield,
    }

    /// Operators (punctuation that is not a bracket, separator, `->` or `...`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Op {
        /// `+`
        Plus,
        /// `-`
        Minus,
        /// `*`
        Star,
        /// `**`
        StarStar,
        /// `/`
        Slash,
        /// `//`
        SlashSlash,
        /// `%`
        Percent,
        /// `~`
        Tilde,
        /// `&`
        Amp,
        /// `|`
        Pipe,
        /// `^`
        Caret,
        /// `<<`
        Shl,
        /// `>>`
        Shr,
        /// `=`
        Assign,
        /// `==`
        EqEq,
        /// `!=`
        NotEq,
        /// `<`
        Lt,
        /// `>`
        Gt,
        /// `<=`
        Le,
        /// `>=`
        Ge,
        /// `+=`
        PlusEq,
        /// `-=`
        MinusEq,
        /// `*=`
        StarEq,
        /// `/=`
        SlashEq,
        /// `//=`
        SlashSlashEq,
        /// `%=`
        PercentEq,
        /// `&=`
        AmpEq,
        /// `|=`
        PipeEq,
        /// `^=`
        CaretEq,
        /// `<<=`
        ShlEq,
        /// `>>=`
        ShrEq,
    }

    /// A token and its byte range.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Token {
        pub kind: TokenKind,
        pub range: TextRange,
    }

    /// Decoded shape of a string/bytes literal token.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct StringInfo {
        pub raw: bool,
        pub bytes: bool,
        pub triple: bool,
        pub quote: char,
        pub terminated: bool,
        /// Range between the quotes.
        pub content: TextRange,
    }

    /// Physical tokens, lossless (ranges tile the text).
    pub fn lex(text: &str) -> Vec<Token> {
        todo!()
    }

    /// Logical stream: physical tokens without trivia plus Indent/Dedent/StatementBreak, with HG
    /// `StarlarkIndentingLexer` bracket recovery.
    pub fn logical(text: &str, tokens: &[Token]) -> Vec<Token> {
        todo!()
    }

    /// Prefix/quote/termination of a string or bytes token; `None` for other tokens.
    pub fn string_info(text: &str, tok: &Token) -> Option<StringInfo> {
        todo!()
    }

    /// The value of a string literal (escape sequences decoded unless raw).
    pub fn unescape(text: &str, info: &StringInfo) -> String {
        todo!()
    }
}

pub mod ast {
    //! Owned tree; every node carries `range: TextRange`. Names are normative; fields may be added.
    use gd_core::TextRange;

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct File {
        pub stmts: Vec<Stmt>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Stmt {
        Expr(ExprStmt),
        Assign(AssignStmt),
        AugAssign(AugAssignStmt),
        TypeDecl(TypeDeclStmt),
        Load(LoadStmt),
        Def(DefStmt),
        If(IfStmt),
        For(ForStmt),
        Return(ReturnStmt),
        Pass(TextRange),
        Break(TextRange),
        Continue(TextRange),
        TypeAlias(TypeAliasStmt),
        Error(ErrorNode),
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Expr {
        Ident(Ident),
        Int(Literal),
        Float(Literal),
        Str(StrLit),
        Bytes(StrLit),
        Bool(Literal),
        None_(TextRange),
        List(ListExpr),
        Tuple(TupleExpr),
        Dict(DictExpr),
        Paren(Box<Expr>, TextRange),
        ListComp(Comp),
        DictComp(Comp),
        Generator(Comp),
        Call(CallExpr),
        Dot(DotExpr),
        Index(IndexExpr),
        Slice(SliceExpr),
        Unary(UnaryExpr),
        Binary(BinaryExpr),
        Cond(CondExpr),
        Lambda(LambdaExpr),
        Star(StarExpr),
        Ellipsis(TextRange),
        Error(ErrorNode),
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Ident {
        pub name: String,
        pub range: TextRange,
    }

    /// Int, float or bool literal: the source text of the token.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Literal {
        pub text: String,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct StrLit {
        /// Unescaped value.
        pub value: String,
        pub raw: bool,
        pub triple: bool,
        pub terminated: bool,
        pub range: TextRange,
        pub content_range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct ListExpr {
        pub elems: Vec<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct TupleExpr {
        pub elems: Vec<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct DictExpr {
        pub entries: Vec<DictEntry>,
        pub range: TextRange,
    }

    /// `key: value`; `value` is `None` when the parser recovered.
    #[derive(Debug, Clone, PartialEq)]
    pub struct DictEntry {
        pub key: Expr,
        pub value: Option<Expr>,
        pub range: TextRange,
    }

    /// List/dict comprehension or generator: `[element for … if …]`, `{element: value for …}`.
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct Comp {
        pub element: Option<Box<Expr>>,
        /// Dict comprehensions only.
        pub value: Option<Box<Expr>>,
        pub clauses: Vec<CompClause>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum CompClause {
        For { target: Option<Expr>, iter: Option<Expr>, range: TextRange },
        If { cond: Option<Expr>, range: TextRange },
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct CallExpr {
        pub callee: Box<Expr>,
        pub args: Vec<Arg>,
        pub lparen: TextRange,
        pub rparen: Option<TextRange>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Arg {
        Positional(Expr),
        Named { name: Ident, value: Expr, range: TextRange },
        Star(Expr, TextRange),
        StarStar(Expr, TextRange),
    }

    /// `object.name`; `name` is `None` after a trailing dot.
    #[derive(Debug, Clone, PartialEq)]
    pub struct DotExpr {
        pub object: Box<Expr>,
        pub name: Option<Ident>,
        pub range: TextRange,
    }

    /// `object[index]`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct IndexExpr {
        pub object: Box<Expr>,
        pub index: Option<Box<Expr>>,
        pub range: TextRange,
    }

    /// `object[start:stop:step]`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct SliceExpr {
        pub object: Box<Expr>,
        pub start: Option<Box<Expr>>,
        pub stop: Option<Box<Expr>>,
        pub step: Option<Box<Expr>>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum UnaryOp {
        Not,
        Neg,
        Pos,
        Invert,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct UnaryExpr {
        pub op: UnaryOp,
        pub op_range: TextRange,
        pub operand: Option<Box<Expr>>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum BinOp {
        Or,
        And,
        Eq,
        NotEq,
        Lt,
        Gt,
        Le,
        Ge,
        In,
        NotIn,
        BitOr,
        BitXor,
        BitAnd,
        Shl,
        Shr,
        Add,
        Sub,
        Mul,
        Div,
        FloorDiv,
        Mod,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct BinaryExpr {
        pub op: BinOp,
        pub op_range: TextRange,
        pub lhs: Box<Expr>,
        pub rhs: Option<Box<Expr>>,
        pub range: TextRange,
    }

    /// `then if cond else else_`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct CondExpr {
        pub then: Box<Expr>,
        pub cond: Option<Box<Expr>>,
        pub else_: Option<Box<Expr>>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct LambdaExpr {
        pub params: Vec<Param>,
        pub body: Option<Box<Expr>>,
        pub range: TextRange,
    }

    /// `*expr` (in assignment targets, tuples, type expressions).
    #[derive(Debug, Clone, PartialEq)]
    pub struct StarExpr {
        pub expr: Option<Box<Expr>>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct LoadStmt {
        pub module: Option<StrLit>,
        pub symbols: Vec<LoadSymbol>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LoadSymbol {
        /// `alias = "..."`.
        pub local: Option<Ident>,
        pub name: StrLit,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct DefStmt {
        pub name: Ident,
        pub type_params: Vec<Ident>,
        pub params: Vec<Param>,
        pub ret: Option<Expr>,
        pub body: Vec<Stmt>,
        pub colon: Option<TextRange>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ParamKind {
        Mandatory,
        Optional,
        Varargs,
        KwOnlyMarker,
        Kwargs,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct Param {
        pub kind: ParamKind,
        pub name: Option<Ident>,
        pub ty: Option<Expr>,
        pub default: Option<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct ExprStmt {
        pub expr: Expr,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct AssignStmt {
        pub targets: Vec<Expr>,
        pub ty: Option<Expr>,
        pub value: Option<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct AugAssignStmt {
        pub target: Expr,
        pub op: TextRange,
        pub value: Option<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct TypeDeclStmt {
        pub name: Ident,
        pub ty: Expr,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct TypeAliasStmt {
        pub name: Ident,
        pub params: Vec<Ident>,
        pub value: Option<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct IfStmt {
        pub cond: Option<Expr>,
        pub then: Vec<Stmt>,
        pub elifs: Vec<(Option<Expr>, Vec<Stmt>)>,
        pub else_: Option<Vec<Stmt>>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct ForStmt {
        pub target: Option<Expr>,
        pub iter: Option<Expr>,
        pub body: Vec<Stmt>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct ReturnStmt {
        pub value: Option<Expr>,
        pub range: TextRange,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct ErrorNode {
        pub message: String,
        pub range: TextRange,
    }

    /// Pre-order visitor over statements and expressions.
    pub trait Visitor {
        fn visit_stmt(&mut self, s: &Stmt) {}
        fn visit_expr(&mut self, e: &Expr) {}
    }

    /// Walks every statement and expression of `f` in source order.
    pub fn walk_file(f: &File, v: &mut dyn Visitor) {
        todo!()
    }
}

/// A syntax error; messages from HG `StarlarkBundle` `parser.*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub range: TextRange,
    pub message: String,
}

/// Result of [`parse`].
#[derive(Debug, Clone, PartialEq)]
pub struct Parse {
    pub file: ast::File,
    pub tokens: Vec<lexer::Token>,
    pub errors: Vec<SyntaxError>,
}

/// Parses `text`; never panics, total on any input.
pub fn parse(text: &str) -> Parse {
    todo!()
}

pub mod query {
    //! Helpers used by sema, runtest and the plugin.
    use super::{Parse, ast};
    use gd_core::TextRange;

    /// A top-level call statement `callee(…, name = "…")`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct RuleCall<'a> {
        pub call: &'a ast::CallExpr,
        pub callee_name: &'a str,
        pub name: Option<&'a ast::StrLit>,
    }

    /// Expression statements at file top level that are calls of a plain name.
    pub fn top_level_calls(f: &ast::File) -> Vec<RuleCall<'_>> {
        todo!()
    }

    /// The value of the named argument `name`.
    pub fn named_arg<'a>(c: &'a ast::CallExpr, name: &str) -> Option<&'a ast::Expr> {
        todo!()
    }

    /// String literals of a list/tuple of string literals (+ concatenations).
    pub fn string_list(e: &ast::Expr) -> Vec<&ast::StrLit> {
        todo!()
    }

    /// A node on the path from the file root to an offset.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum NodeRef<'a> {
        Stmt(&'a ast::Stmt),
        Expr(&'a ast::Expr),
        Arg(&'a ast::Arg),
        Param(&'a ast::Param),
    }

    /// Nodes containing `offset`, outermost first (innermost last).
    pub fn path_at(f: &ast::File, offset: u32) -> Vec<NodeRef<'_>> {
        todo!()
    }

    /// A BUILD-file rule target (call with `name = "lit"`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct BuildTarget {
        pub kind: String,
        pub name: String,
        pub name_range: TextRange,
        pub callee_range: TextRange,
        pub call_range: TextRange,
        pub tags: Vec<String>,
        /// 0-based line of the call.
        pub line: u32,
    }

    /// Rule targets of a BUILD file.
    pub fn build_targets(p: &Parse, text: &str) -> Vec<BuildTarget> {
        todo!()
    }
}

pub mod highlight {
    use gd_core::TextRange;

    /// Lexical highlight kinds (a subset of the SDK syntax-provider kinds).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum HlKind {
        Keyword,
        String,
        StringSpecial,
        Escape,
        Number,
        Constant,
        Comment,
        DocComment,
        Function,
        FunctionCall,
        Builtin,
        Variable,
        Property,
        Attribute,
        Operator,
        Punctuation,
    }

    impl HlKind {
        /// The exact syntax-provider kind string (`"keyword"`, `"string-special"`, …).
        pub fn as_sdk_str(self) -> &'static str {
            todo!()
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct HlToken {
        pub range: TextRange,
        pub kind: HlKind,
    }

    /// Lexical highlights; sorted, non-overlapping.
    pub fn highlights(text: &str) -> Vec<HlToken> {
        todo!()
    }
}

pub mod outline {
    use super::{FileKind, Parse};
    use gd_core::TextRange;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OutlineItem {
        pub name: String,
        pub detail: Option<String>,
        /// SDK symbol kind.
        pub kind: &'static str,
        pub range: TextRange,
        pub name_range: TextRange,
        /// Index of the parent item in the returned list.
        pub parent: Option<usize>,
    }

    /// HG StructureView: defs, type aliases, top-level assigned names, rule targets (detail = rule kind).
    pub fn outline(p: &Parse, kind: FileKind, text: &str) -> Vec<OutlineItem> {
        todo!()
    }
}

pub mod folding {
    use super::Parse;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum FoldKind {
        Region,
        Comment,
        Imports,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Fold {
        pub start_line: u32,
        pub end_line: u32,
        pub kind: FoldKind,
    }

    /// Calls, lists, dicts, defs, `# region`, comment runs, load blocks (Imports).
    pub fn folds(p: &Parse, text: &str, li: &gd_core::LineIndex) -> Vec<Fold> {
        todo!()
    }
}

/// Selection ranges at `offset`, innermost → outermost (with a string-content step).
pub fn selection_ranges(p: &Parse, text: &str, offset: u32) -> Vec<TextRange> {
    todo!()
}
