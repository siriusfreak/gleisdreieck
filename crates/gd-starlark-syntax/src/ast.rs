//! Owned tree; every node carries `range: TextRange`. Names are normative; fields may be added.
//!
//! Shape notes (port of HG PSI, `L/starlark/psi/**`):
//! - `(a, b)` is `Paren(Tuple)`, `()` is an empty `Tuple` whose range includes the parentheses; a generator
//!   `(x for x in y)`, a list comprehension and a dict comprehension replace the bracket node (range includes the
//!   brackets).
//! - An assignment has exactly one entry in `targets` (the whole left side, a `Tuple` for `a, b = …`); Starlark has no
//!   chained assignment (`a = b = 1` is a syntax error, as in HG).
//! - Statements of an unexpectedly indented block are flattened into the enclosing list after a `Stmt::Error`
//!   (HG `unexpected_block` is a private rule).
//! - Missing mandatory children are `Expr::Error` nodes with an empty range; missing optional ones are `None`.
use gd_core::TextRange;

/// A parsed file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct File {
    /// Top-level statements.
    pub stmts: Vec<Stmt>,
    /// `0..text.len()`.
    pub range: TextRange,
}

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// An expression statement.
    Expr(ExprStmt),
    /// `a = b`, `a: T = b`, `a.b: T`.
    Assign(AssignStmt),
    /// `a += b`.
    AugAssign(AugAssignStmt),
    /// `name: T`.
    TypeDecl(TypeDeclStmt),
    /// `load(…)`.
    Load(LoadStmt),
    /// `def`.
    Def(DefStmt),
    /// `if`/`elif`/`else`.
    If(IfStmt),
    /// `for`.
    For(ForStmt),
    /// `return`.
    Return(ReturnStmt),
    /// `pass`.
    Pass(TextRange),
    /// `break`.
    Break(TextRange),
    /// `continue`.
    Continue(TextRange),
    /// `type Name = T`.
    TypeAlias(TypeAliasStmt),
    /// Tokens the parser skipped (also in `Parse::errors`).
    Error(ErrorNode),
}

/// An expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A name.
    Ident(Ident),
    /// Integer literal.
    Int(Literal),
    /// Float literal.
    Float(Literal),
    /// String literal.
    Str(StrLit),
    /// Bytes literal.
    Bytes(StrLit),
    /// `True` / `False`.
    Bool(Literal),
    /// `None`.
    None_(TextRange),
    /// `[a, b]`.
    List(ListExpr),
    /// `a, b`, `()`.
    Tuple(TupleExpr),
    /// `{k: v}`.
    Dict(DictExpr),
    /// `( expr )`; the range includes the parentheses.
    Paren(Box<Expr>, TextRange),
    /// `[x for …]`.
    ListComp(Comp),
    /// `{k: v for …}`.
    DictComp(Comp),
    /// `(x for …)` (not Starlark; reported by an inspection).
    Generator(Comp),
    /// `f(args)`.
    Call(CallExpr),
    /// `a.b`.
    Dot(DotExpr),
    /// `a[i]`.
    Index(IndexExpr),
    /// `a[i:j:k]`.
    Slice(SliceExpr),
    /// `not a`, `-a`, `+a`, `~a`.
    Unary(UnaryExpr),
    /// `a op b`.
    Binary(BinaryExpr),
    /// `a if c else b`.
    Cond(CondExpr),
    /// `lambda params: body`.
    Lambda(LambdaExpr),
    /// `*a`.
    Star(StarExpr),
    /// `...` (types only).
    Ellipsis(TextRange),
    /// A missing expression (empty range) after an error.
    Error(ErrorNode),
}

/// A name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ident {
    /// The name (empty for a missing name after an error).
    pub name: String,
    /// Range of the name.
    pub range: TextRange,
}

/// Int, float or bool literal: the source text of the token.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Literal {
    /// Source text.
    pub text: String,
    /// Range.
    pub range: TextRange,
}

/// A string or bytes literal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StrLit {
    /// Unescaped value.
    pub value: String,
    /// `r` prefix.
    pub raw: bool,
    /// Triple-quoted.
    pub triple: bool,
    /// Closing quote present.
    pub terminated: bool,
    /// Whole literal including prefix and quotes.
    pub range: TextRange,
    /// Between the quotes.
    pub content_range: TextRange,
}

/// `[a, b]`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ListExpr {
    /// Elements.
    pub elems: Vec<Expr>,
    /// Range including brackets.
    pub range: TextRange,
}

/// `a, b`, `(a, b)` (inside a `Paren`) or `()`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TupleExpr {
    /// Elements.
    pub elems: Vec<Expr>,
    /// Range.
    pub range: TextRange,
}

/// `{k: v, **d}`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DictExpr {
    /// Entries.
    pub entries: Vec<DictEntry>,
    /// Range including braces.
    pub range: TextRange,
}

/// `key: value`; `value` is `None` when the parser recovered. `**d` is an entry with `double_star` and the operand
/// in `key` (not Starlark; HG accepts and an inspection reports it).
#[derive(Debug, Clone, PartialEq)]
pub struct DictEntry {
    /// Key (the operand of `**`).
    pub key: Expr,
    /// Value.
    pub value: Option<Expr>,
    /// Range.
    pub range: TextRange,
    /// `**operand` entry (added by WP1).
    pub double_star: bool,
}

/// List/dict comprehension or generator: `[element for … if …]`, `{element: value for …}`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Comp {
    /// Element (key for dict comprehensions).
    pub element: Option<Box<Expr>>,
    /// Dict comprehensions only.
    pub value: Option<Box<Expr>>,
    /// `for` and `if` clauses in source order.
    pub clauses: Vec<CompClause>,
    /// Range including brackets.
    pub range: TextRange,
}

/// A clause of a comprehension.
#[derive(Debug, Clone, PartialEq)]
pub enum CompClause {
    /// `for target in iter`.
    For {
        /// Loop target.
        target: Option<Expr>,
        /// Iterated expression.
        iter: Option<Expr>,
        /// Range of the clause.
        range: TextRange,
    },
    /// `if cond`.
    If {
        /// Condition.
        cond: Option<Expr>,
        /// Range of the clause.
        range: TextRange,
    },
}

/// `callee(args)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CallExpr {
    /// Called expression.
    pub callee: Box<Expr>,
    /// Arguments.
    pub args: Vec<Arg>,
    /// `(`.
    pub lparen: TextRange,
    /// `)`, `None` when missing.
    pub rparen: Option<TextRange>,
    /// Range from callee start.
    pub range: TextRange,
}

/// A call argument.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// `expr`.
    Positional(Expr),
    /// `name = value`.
    Named {
        /// Name.
        name: Ident,
        /// Value (`Expr::Error` when missing).
        value: Expr,
        /// Range.
        range: TextRange,
    },
    /// `*expr`.
    Star(Expr, TextRange),
    /// `**expr`.
    StarStar(Expr, TextRange),
}

/// `object.name`; `name` is `None` after a trailing dot.
#[derive(Debug, Clone, PartialEq)]
pub struct DotExpr {
    /// Object.
    pub object: Box<Expr>,
    /// Attribute name.
    pub name: Option<Ident>,
    /// Range.
    pub range: TextRange,
}

/// `object[index]`.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexExpr {
    /// Object.
    pub object: Box<Expr>,
    /// Index.
    pub index: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// `object[start:stop:step]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SliceExpr {
    /// Object.
    pub object: Box<Expr>,
    /// Start.
    pub start: Option<Box<Expr>>,
    /// Stop.
    pub stop: Option<Box<Expr>>,
    /// Step.
    pub step: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// Prefix operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// `not`
    Not,
    /// `-`
    Neg,
    /// `+`
    Pos,
    /// `~`
    Invert,
}

/// `op operand`.
#[derive(Debug, Clone, PartialEq)]
pub struct UnaryExpr {
    /// Operator.
    pub op: UnaryOp,
    /// Operator range.
    pub op_range: TextRange,
    /// Operand.
    pub operand: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// Binary operators. `Pow` (`**`, added by WP1) is not Starlark; HG accepts it and an inspection reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    /// `or`
    Or,
    /// `and`
    And,
    /// `==`
    Eq,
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
    /// `in`
    In,
    /// `not in`
    NotIn,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `&`
    BitAnd,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `//`
    FloorDiv,
    /// `%`
    Mod,
    /// `**`
    Pow,
}

impl BinOp {
    /// Source text of the operator.
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::Or => "or",
            BinOp::And => "and",
            BinOp::Eq => "==",
            BinOp::NotEq => "!=",
            BinOp::Lt => "<",
            BinOp::Gt => ">",
            BinOp::Le => "<=",
            BinOp::Ge => ">=",
            BinOp::In => "in",
            BinOp::NotIn => "not in",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::BitAnd => "&",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::FloorDiv => "//",
            BinOp::Mod => "%",
            BinOp::Pow => "**",
        }
    }
}

/// `lhs op rhs`.
#[derive(Debug, Clone, PartialEq)]
pub struct BinaryExpr {
    /// Operator.
    pub op: BinOp,
    /// Operator range (both tokens of `not in`).
    pub op_range: TextRange,
    /// Left operand.
    pub lhs: Box<Expr>,
    /// Right operand.
    pub rhs: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// `then if cond else else_`.
#[derive(Debug, Clone, PartialEq)]
pub struct CondExpr {
    /// Value when true.
    pub then: Box<Expr>,
    /// Condition.
    pub cond: Option<Box<Expr>>,
    /// Value when false.
    pub else_: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// `lambda params: body`.
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaExpr {
    /// Parameters (no annotations).
    pub params: Vec<Param>,
    /// Body.
    pub body: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// `*expr` (in assignment targets, tuples, type expressions).
#[derive(Debug, Clone, PartialEq)]
pub struct StarExpr {
    /// Operand.
    pub expr: Option<Box<Expr>>,
    /// Range.
    pub range: TextRange,
}

/// `load("module", "a", b = "c")`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadStmt {
    /// Module string (`None` when missing or not a string).
    pub module: Option<StrLit>,
    /// Loaded symbols.
    pub symbols: Vec<LoadSymbol>,
    /// Range.
    pub range: TextRange,
}

/// One loaded symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadSymbol {
    /// `alias = "..."`.
    pub local: Option<Ident>,
    /// The exported name.
    pub name: StrLit,
}

impl LoadSymbol {
    /// The name this symbol binds locally (alias, else the string value).
    pub fn local_name(&self) -> &str {
        self.local.as_ref().map_or(self.name.value.as_str(), |i| i.name.as_str())
    }
}

/// `def name[T](params) -> ret: body`.
#[derive(Debug, Clone, PartialEq)]
pub struct DefStmt {
    /// Name (empty when missing).
    pub name: Ident,
    /// Type parameters.
    pub type_params: Vec<Ident>,
    /// Parameters.
    pub params: Vec<Param>,
    /// Return type.
    pub ret: Option<Expr>,
    /// Body.
    pub body: Vec<Stmt>,
    /// The header `:`.
    pub colon: Option<TextRange>,
    /// Range.
    pub range: TextRange,
}

/// Kind of a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamKind {
    /// `x`.
    Mandatory,
    /// `x = default`.
    Optional,
    /// `*args`.
    Varargs,
    /// Bare `*`.
    KwOnlyMarker,
    /// `**kwargs`.
    Kwargs,
}

/// A parameter of a `def` or `lambda`.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// Kind.
    pub kind: ParamKind,
    /// Name (`None` for `*` and a missing name).
    pub name: Option<Ident>,
    /// Type annotation.
    pub ty: Option<Expr>,
    /// Default value.
    pub default: Option<Expr>,
    /// Range.
    pub range: TextRange,
}

/// An expression statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ExprStmt {
    /// Expression.
    pub expr: Expr,
    /// Range.
    pub range: TextRange,
}

/// `target = value` or `target: ty = value`.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignStmt {
    /// The left side (one entry; see the module docs).
    pub targets: Vec<Expr>,
    /// Type annotation.
    pub ty: Option<Expr>,
    /// Value (`None` when missing, or for an annotated non-name target without value).
    pub value: Option<Expr>,
    /// Range.
    pub range: TextRange,
}

/// `target op= value`.
#[derive(Debug, Clone, PartialEq)]
pub struct AugAssignStmt {
    /// Target.
    pub target: Expr,
    /// Operator range.
    pub op: TextRange,
    /// Value.
    pub value: Option<Expr>,
    /// Range.
    pub range: TextRange,
    /// Type annotation of `x: T += 1` (accepted by HG, rejected by Bazel; added by WP1).
    pub ty: Option<Expr>,
}

/// `name: ty`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDeclStmt {
    /// Declared name.
    pub name: Ident,
    /// Type (`Expr::Error` when missing).
    pub ty: Expr,
    /// Range.
    pub range: TextRange,
}

/// `type Name[T] = value`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeAliasStmt {
    /// Alias name.
    pub name: Ident,
    /// Type parameters.
    pub params: Vec<Ident>,
    /// Aliased type.
    pub value: Option<Expr>,
    /// Range.
    pub range: TextRange,
}

/// `if`/`elif`/`else`.
#[derive(Debug, Clone, PartialEq)]
pub struct IfStmt {
    /// Condition.
    pub cond: Option<Expr>,
    /// Then block.
    pub then: Vec<Stmt>,
    /// `elif` clauses.
    pub elifs: Vec<(Option<Expr>, Vec<Stmt>)>,
    /// `else` block.
    pub else_: Option<Vec<Stmt>>,
    /// Range.
    pub range: TextRange,
}

/// `for target in iter: body`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForStmt {
    /// Loop target.
    pub target: Option<Expr>,
    /// Iterated expression.
    pub iter: Option<Expr>,
    /// Body.
    pub body: Vec<Stmt>,
    /// Range.
    pub range: TextRange,
}

/// `return value`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnStmt {
    /// Value.
    pub value: Option<Expr>,
    /// Range.
    pub range: TextRange,
}

/// A syntax error in the tree (also listed in `Parse::errors`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ErrorNode {
    /// Message.
    pub message: String,
    /// Range (may be empty).
    pub range: TextRange,
}

impl Stmt {
    /// The statement's range.
    pub fn range(&self) -> TextRange {
        match self {
            Stmt::Expr(s) => s.range,
            Stmt::Assign(s) => s.range,
            Stmt::AugAssign(s) => s.range,
            Stmt::TypeDecl(s) => s.range,
            Stmt::Load(s) => s.range,
            Stmt::Def(s) => s.range,
            Stmt::If(s) => s.range,
            Stmt::For(s) => s.range,
            Stmt::Return(s) => s.range,
            Stmt::Pass(r) | Stmt::Break(r) | Stmt::Continue(r) => *r,
            Stmt::TypeAlias(s) => s.range,
            Stmt::Error(e) => e.range,
        }
    }
}

impl Expr {
    /// The expression's range.
    pub fn range(&self) -> TextRange {
        match self {
            Expr::Ident(i) => i.range,
            Expr::Int(l) | Expr::Float(l) | Expr::Bool(l) => l.range,
            Expr::Str(s) | Expr::Bytes(s) => s.range,
            Expr::None_(r) | Expr::Ellipsis(r) | Expr::Paren(_, r) => *r,
            Expr::List(l) => l.range,
            Expr::Tuple(t) => t.range,
            Expr::Dict(d) => d.range,
            Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => c.range,
            Expr::Call(c) => c.range,
            Expr::Dot(d) => d.range,
            Expr::Index(i) => i.range,
            Expr::Slice(s) => s.range,
            Expr::Unary(u) => u.range,
            Expr::Binary(b) => b.range,
            Expr::Cond(c) => c.range,
            Expr::Lambda(l) => l.range,
            Expr::Star(s) => s.range,
            Expr::Error(e) => e.range,
        }
    }

    /// The expression without enclosing parentheses.
    pub fn unparen(&self) -> &Expr {
        let mut e = self;
        while let Expr::Paren(inner, _) = e {
            e = inner;
        }
        e
    }

    /// The name if this is a plain identifier.
    pub fn as_ident(&self) -> Option<&Ident> {
        match self {
            Expr::Ident(i) => Some(i),
            _ => None,
        }
    }

    /// The literal if this is a string (not bytes).
    pub fn as_str(&self) -> Option<&StrLit> {
        match self {
            Expr::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `a.b.c` for a chain of names, `a` for a name; `None` otherwise.
    pub fn dotted_name(&self) -> Option<String> {
        match self {
            Expr::Ident(i) => Some(i.name.clone()),
            Expr::Dot(d) => {
                let mut s = d.object.dotted_name()?;
                s.push('.');
                s.push_str(&d.name.as_ref()?.name);
                Some(s)
            }
            _ => None,
        }
    }
}

impl Arg {
    /// The argument's range.
    pub fn range(&self) -> TextRange {
        match self {
            Arg::Positional(e) => e.range(),
            Arg::Named { range, .. } | Arg::Star(_, range) | Arg::StarStar(_, range) => *range,
        }
    }

    /// The argument's value expression.
    pub fn value(&self) -> &Expr {
        match self {
            Arg::Positional(e) | Arg::Star(e, _) | Arg::StarStar(e, _) => e,
            Arg::Named { value, .. } => value,
        }
    }

    /// The name of a named argument.
    pub fn name(&self) -> Option<&Ident> {
        match self {
            Arg::Named { name, .. } => Some(name),
            _ => None,
        }
    }
}

impl CompClause {
    /// The clause's range.
    pub fn range(&self) -> TextRange {
        match self {
            CompClause::For { range, .. } | CompClause::If { range, .. } => *range,
        }
    }
}

/// Pre-order visitor over statements and expressions.
pub trait Visitor {
    /// Called for every statement before its children.
    fn visit_stmt(&mut self, _s: &Stmt) {}
    /// Called for every expression before its children.
    fn visit_expr(&mut self, _e: &Expr) {}
}

/// Walks every statement and expression of `f` in source order (pre-order). Parameters' type annotations and
/// defaults, argument values, dict keys/values and comprehension clauses are visited as expressions.
pub fn walk_file(f: &File, v: &mut dyn Visitor) {
    for s in &f.stmts {
        walk_stmt(s, v);
    }
}

/// Walks one statement and its descendants (pre-order).
pub fn walk_stmt(s: &Stmt, v: &mut dyn Visitor) {
    v.visit_stmt(s);
    let block = |b: &[Stmt], v: &mut dyn Visitor| {
        for s in b {
            walk_stmt(s, v);
        }
    };
    match s {
        Stmt::Expr(e) => walk_expr(&e.expr, v),
        Stmt::Assign(a) => {
            for t in &a.targets {
                walk_expr(t, v);
            }
            walk_opt(a.ty.as_ref(), v);
            walk_opt(a.value.as_ref(), v);
        }
        Stmt::AugAssign(a) => {
            walk_expr(&a.target, v);
            walk_opt(a.ty.as_ref(), v);
            walk_opt(a.value.as_ref(), v);
        }
        Stmt::TypeDecl(t) => walk_expr(&t.ty, v),
        Stmt::Def(d) => {
            walk_params(&d.params, v);
            walk_opt(d.ret.as_ref(), v);
            block(&d.body, v);
        }
        Stmt::If(i) => {
            walk_opt(i.cond.as_ref(), v);
            block(&i.then, v);
            for (c, b) in &i.elifs {
                walk_opt(c.as_ref(), v);
                block(b, v);
            }
            if let Some(b) = &i.else_ {
                block(b, v);
            }
        }
        Stmt::For(f) => {
            walk_opt(f.target.as_ref(), v);
            walk_opt(f.iter.as_ref(), v);
            block(&f.body, v);
        }
        Stmt::Return(r) => walk_opt(r.value.as_ref(), v),
        Stmt::TypeAlias(t) => walk_opt(t.value.as_ref(), v),
        Stmt::Load(_) | Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Error(_) => {}
    }
}

fn walk_opt(e: Option<&Expr>, v: &mut dyn Visitor) {
    if let Some(e) = e {
        walk_expr(e, v);
    }
}

fn walk_params(params: &[Param], v: &mut dyn Visitor) {
    for p in params {
        walk_opt(p.ty.as_ref(), v);
        walk_opt(p.default.as_ref(), v);
    }
}

fn walk_comp(c: &Comp, v: &mut dyn Visitor) {
    walk_opt(c.element.as_deref(), v);
    walk_opt(c.value.as_deref(), v);
    for cl in &c.clauses {
        match cl {
            CompClause::For { target, iter, .. } => {
                walk_opt(target.as_ref(), v);
                walk_opt(iter.as_ref(), v);
            }
            CompClause::If { cond, .. } => walk_opt(cond.as_ref(), v),
        }
    }
}

/// Walks one expression and its descendants (pre-order).
pub fn walk_expr(e: &Expr, v: &mut dyn Visitor) {
    v.visit_expr(e);
    match e {
        Expr::List(l) => l.elems.iter().for_each(|x| walk_expr(x, v)),
        Expr::Tuple(t) => t.elems.iter().for_each(|x| walk_expr(x, v)),
        Expr::Dict(d) => {
            for en in &d.entries {
                walk_expr(&en.key, v);
                walk_opt(en.value.as_ref(), v);
            }
        }
        Expr::Paren(inner, _) => walk_expr(inner, v),
        Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => walk_comp(c, v),
        Expr::Call(c) => {
            walk_expr(&c.callee, v);
            for a in &c.args {
                walk_expr(a.value(), v);
            }
        }
        Expr::Dot(d) => walk_expr(&d.object, v),
        Expr::Index(i) => {
            walk_expr(&i.object, v);
            walk_opt(i.index.as_deref(), v);
        }
        Expr::Slice(s) => {
            walk_expr(&s.object, v);
            walk_opt(s.start.as_deref(), v);
            walk_opt(s.stop.as_deref(), v);
            walk_opt(s.step.as_deref(), v);
        }
        Expr::Unary(u) => walk_opt(u.operand.as_deref(), v),
        Expr::Binary(b) => {
            walk_expr(&b.lhs, v);
            walk_opt(b.rhs.as_deref(), v);
        }
        Expr::Cond(c) => {
            walk_expr(&c.then, v);
            walk_opt(c.cond.as_deref(), v);
            walk_opt(c.else_.as_deref(), v);
        }
        Expr::Lambda(l) => {
            walk_params(&l.params, v);
            walk_opt(l.body.as_deref(), v);
        }
        Expr::Star(s) => walk_opt(s.expr.as_deref(), v),
        Expr::Ident(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bytes(_)
        | Expr::Bool(_)
        | Expr::None_(_)
        | Expr::Ellipsis(_)
        | Expr::Error(_) => {}
    }
}
