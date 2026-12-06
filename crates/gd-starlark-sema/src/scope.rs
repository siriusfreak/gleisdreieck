//! Scopes, bindings and name resolution (port of HG `SearchUtils.kt`, `StarlarkBindings.kt`,
//! `StarlarkLocalVariableReference.kt` and the scope index of `StarlarkVariableUsageInspection.kt`).
//!
//! Starlark spec scoping (<https://github.com/bazelbuild/starlark/blob/6dd78ee/spec.md#name-binding-and-variables>):
//! scope roots are the file, `def`, `lambda` and comprehensions. A name resolves to the **first** binding of the
//! innermost scope that binds it, in HG's processing order: `load` bindings first (file), parameters first
//! (functions), then the statements in source order, where the variables of a `for` statement follow its body and
//! are visible only inside the loop or after it. Enclosing `for` loops of the reference are searched first
//! (innermost first). Parameter defaults and annotations resolve in the enclosing scope; the first `for` clause of a
//! comprehension resolves in the enclosing scope, everything else in the comprehension scope. Type expressions see
//! every binding; values do not see type aliases and type parameters (HG `isValueName`).

use gd_core::TextRange;
use gd_starlark_syntax::FileKind;
use gd_starlark_syntax::ast::*;
use std::collections::HashMap;

/// Kind of a scope root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    File,
    Def,
    Lambda,
    Comp,
}

/// A scope root.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scope {
    pub kind: ScopeKind,
    /// The whole `def`, lambda or comprehension (file: everything).
    pub range: TextRange,
    pub parent: Option<u32>,
    /// Binding ids of this scope by name, in HG processing order.
    pub by_name: HashMap<String, Vec<u32>>,
    /// Name of a `def` scope.
    pub name: Option<String>,
    /// Comprehensions: start of the first loop target (the element expression comes before it).
    pub comp_first: Option<u32>,
}

/// What introduces a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindKind {
    /// `x = …`, `x: T = …` (also destructured names).
    Assign,
    /// `x: T`.
    TypeDecl,
    /// `def x`.
    Def,
    /// A parameter of a `def` or `lambda`.
    Param(ParamKind),
    /// A loaded symbol (`load_ix` indexes [`Analysis::loads`], `sym_ix` its symbols).
    Load { load_ix: u32, sym_ix: u32 },
    /// The target of a `for` statement.
    For,
    /// The target of a comprehension clause.
    Comp,
    /// `type X = …`.
    TypeAlias,
    /// `def f[T]` / `type X[T]`.
    TypeParam,
}

/// One binding (a declaration site of a name).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Binding {
    pub name: String,
    /// The name occurrence (for `load("m", "x")` the string **content**).
    pub range: TextRange,
    pub kind: BindKind,
    pub scope: u32,
    /// The binding statement, `def`, `for`, `load`, comprehension or callable.
    pub site: TextRange,
    /// HG `isTopLevel`: an assignment/declaration, `def` or type alias directly in the file's statement list.
    pub top_level: bool,
    /// Index into [`Analysis::fors`] for `for` variables.
    pub for_ix: Option<u32>,
    /// An earlier binding of the same name in the same scope that this one re-binds (HG: the reference of a binding
    /// occurrence resolves to it).
    pub first: Option<u32>,
}

impl Binding {
    /// HG `isValueName`: type aliases and type parameters live in the type namespace only.
    pub fn is_value(&self) -> bool {
        !matches!(self.kind, BindKind::TypeAlias | BindKind::TypeParam)
    }

    /// An assignment or declaration (HG `StarlarkBindingStatement`).
    pub fn in_binding_stmt(&self) -> bool {
        matches!(self.kind, BindKind::Assign | BindKind::TypeDecl)
    }
}

/// A `for` statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ForInfo {
    pub scope: u32,
    pub stmt: TextRange,
    /// First to last statement of the body (empty when there is none).
    pub body: TextRange,
}

/// A name occurrence: a read, or a binding occurrence (`own` is set).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ref {
    pub name: String,
    pub range: TextRange,
    /// Scope where the lookup starts.
    pub scope: u32,
    /// Binding declared by this occurrence.
    pub own: Option<u32>,
    /// In a type expression.
    pub in_type: bool,
    /// Header type parameters visible first (index into [`Analysis::headers`]).
    pub header: Option<u32>,
    /// Resolved binding (reads only).
    pub target: Option<u32>,
    /// Inside a comprehension (HG skips its "resolve" fallback there).
    pub in_comp: bool,
    /// The object of a dot expression (`a` in `a.b`; HG "qualified" references are not checked for definedness).
    pub dot_object: bool,
}

/// One `load` statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoadInfo {
    /// Module label (unescaped) and the literal's range / content range.
    pub module: Option<(String, TextRange, TextRange)>,
    pub stmt: TextRange,
    pub symbols: Vec<LoadSym>,
    pub top_level: bool,
}

/// One loaded symbol.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoadSym {
    /// Local name (alias or the string value).
    pub local: String,
    /// Range of the alias identifier, else the string content.
    pub local_range: TextRange,
    /// Exported name (string value).
    pub name: String,
    /// The string literal.
    pub name_range: TextRange,
    /// Between the quotes.
    pub name_content: TextRange,
    /// `alias = "name"` form.
    pub named: bool,
    pub binding: Option<u32>,
}

/// Per-document analysis: scopes, bindings, reference → binding map, load table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Analysis {
    pub(crate) kind: Option<FileKind>,
    pub(crate) scopes: Vec<Scope>,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) fors: Vec<ForInfo>,
    /// Sorted by start offset.
    pub(crate) refs: Vec<Ref>,
    pub(crate) loads: Vec<LoadInfo>,
    pub(crate) headers: Vec<Vec<u32>>,
}

/// Lookup context of an expression.
#[derive(Debug, Clone, Copy, Default)]
struct Ctx {
    in_type: bool,
    header: Option<u32>,
    in_comp: bool,
}

impl Ctx {
    fn ty(self, header: Option<u32>) -> Ctx {
        Ctx { in_type: true, header, in_comp: self.in_comp }
    }
    fn value(self) -> Ctx {
        Ctx { in_type: false, header: None, in_comp: self.in_comp }
    }
}

struct Builder {
    a: Analysis,
}

/// Builds the analysis of a parsed file.
pub(crate) fn build(file: &File, kind: FileKind) -> Analysis {
    let mut b = Builder { a: Analysis { kind: Some(kind), ..Analysis::default() } };
    let root = b.new_scope(ScopeKind::File, file.range, None, None);
    // HG `searchInLoads`: load bindings come first in the file scope.
    for s in &file.stmts {
        if let Stmt::Load(l) = s {
            b.load(l, root, true);
        }
    }
    for s in &file.stmts {
        if !matches!(s, Stmt::Load(_)) {
            b.stmt(s, root, true, Ctx::default());
        }
    }
    let mut a = b.a;
    a.refs.sort_by_key(|r| (r.range.start, r.range.end));
    resolve_all(&mut a);
    a
}

impl Builder {
    fn new_scope(&mut self, kind: ScopeKind, range: TextRange, parent: Option<u32>, name: Option<String>) -> u32 {
        let id = ix(self.a.scopes.len());
        self.a.scopes.push(Scope { kind, range, parent, by_name: HashMap::new(), name, comp_first: None });
        id
    }

    /// Creates a binding without placing it in its scope's processing order.
    #[allow(clippy::too_many_arguments)]
    fn binding(&mut self, name: &str, range: TextRange, kind: BindKind, scope: u32, site: TextRange, top: bool) -> u32 {
        let id = ix(self.a.bindings.len());
        self.a.bindings.push(Binding {
            name: name.to_string(),
            range,
            kind,
            scope,
            site,
            top_level: top,
            for_ix: None,
            first: None,
        });
        self.a.refs.push(Ref {
            name: name.to_string(),
            range,
            scope,
            own: Some(id),
            in_type: false,
            header: None,
            target: None,
            in_comp: false,
            dot_object: false,
        });
        id
    }

    fn order(&mut self, scope: u32, id: u32) {
        let Some((name, start)) = self.a.bindings.get(id as usize).map(|b| (b.name.clone(), b.range.start)) else {
            return;
        };
        if let Some(s) = self.a.scopes.get_mut(scope as usize) {
            if s.kind == ScopeKind::Comp {
                s.comp_first = Some(s.comp_first.map_or(start, |f| f.min(start)));
            }
            s.by_name.entry(name).or_default().push(id);
        }
    }

    fn bind(&mut self, name: &Ident, kind: BindKind, scope: u32, site: TextRange, top: bool) -> Option<u32> {
        if name.name.is_empty() {
            return None;
        }
        let id = self.binding(&name.name, name.range, kind, scope, site, top);
        self.order(scope, id);
        Some(id)
    }

    fn read(&mut self, i: &Ident, scope: u32, ctx: Ctx) {
        self.read_flagged(i, scope, ctx, false);
    }

    fn read_flagged(&mut self, i: &Ident, scope: u32, ctx: Ctx, dot_object: bool) {
        if i.name.is_empty() {
            return;
        }
        self.a.refs.push(Ref {
            name: i.name.clone(),
            range: i.range,
            scope,
            own: None,
            in_type: ctx.in_type,
            header: ctx.header,
            target: None,
            in_comp: ctx.in_comp,
            dot_object,
        });
    }

    fn load(&mut self, l: &LoadStmt, scope: u32, top: bool) {
        let load_ix = ix(self.a.loads.len());
        let module = l.module.as_ref().map(|m| (m.value.clone(), m.range, m.content_range));
        let mut symbols = Vec::new();
        for (i, sym) in l.symbols.iter().enumerate() {
            let (local, local_range, named) = match &sym.local {
                Some(alias) => (alias.name.clone(), alias.range, true),
                None => (sym.name.value.clone(), sym.name.content_range, false),
            };
            let binding = if local.is_empty() || local == "_" {
                None
            } else {
                let kind = BindKind::Load { load_ix, sym_ix: ix(i) };
                let id = self.binding(&local, local_range, kind, scope, l.range, false);
                self.order(scope, id);
                Some(id)
            };
            symbols.push(LoadSym {
                local,
                local_range,
                name: sym.name.value.clone(),
                name_range: sym.name.range,
                name_content: sym.name.content_range,
                named,
                binding,
            });
        }
        self.a.loads.push(LoadInfo { module, stmt: l.range, symbols, top_level: top });
    }

    fn block(&mut self, stmts: &[Stmt], scope: u32, ctx: Ctx) {
        for s in stmts {
            self.stmt(s, scope, false, ctx);
        }
    }

    fn stmt(&mut self, s: &Stmt, scope: u32, top: bool, ctx: Ctx) {
        let ctx = ctx.value();
        match s {
            Stmt::Expr(e) => self.expr(&e.expr, scope, ctx),
            Stmt::Assign(a) => {
                if let Some(v) = &a.value {
                    self.expr(v, scope, ctx);
                }
                if let Some(t) = &a.ty {
                    self.expr(t, scope, ctx.ty(None));
                }
                for t in &a.targets {
                    self.target(t, BindKind::Assign, scope, a.range, top, None, ctx);
                }
            }
            Stmt::AugAssign(a) => {
                // Not a binding statement in HG: the target is a read.
                self.expr(&a.target, scope, ctx);
                if let Some(t) = &a.ty {
                    self.expr(t, scope, ctx.ty(None));
                }
                if let Some(v) = &a.value {
                    self.expr(v, scope, ctx);
                }
            }
            Stmt::TypeDecl(t) => {
                self.expr(&t.ty, scope, ctx.ty(None));
                self.bind(&t.name, BindKind::TypeDecl, scope, t.range, top);
            }
            Stmt::Load(l) => self.load(l, scope, top),
            Stmt::Def(d) => self.def(d, scope, top, ctx),
            Stmt::If(i) => {
                if let Some(c) = &i.cond {
                    self.expr(c, scope, ctx);
                }
                self.block(&i.then, scope, ctx);
                for (c, b) in &i.elifs {
                    if let Some(c) = c {
                        self.expr(c, scope, ctx);
                    }
                    self.block(b, scope, ctx);
                }
                if let Some(b) = &i.else_ {
                    self.block(b, scope, ctx);
                }
            }
            Stmt::For(f) => {
                if let Some(it) = &f.iter {
                    self.expr(it, scope, ctx);
                }
                let body = match (f.body.first(), f.body.last()) {
                    (Some(a), Some(b)) => TextRange::new(a.range().start, b.range().end),
                    _ => TextRange::empty(f.range.end),
                };
                let for_ix = ix(self.a.fors.len());
                self.a.fors.push(ForInfo { scope, stmt: f.range, body });
                self.block(&f.body, scope, ctx);
                // Loop variables follow the body in HG's processing order.
                if let Some(t) = &f.target {
                    self.target(t, BindKind::For, scope, f.range, false, Some(for_ix), ctx);
                }
            }
            Stmt::Return(r) => {
                if let Some(v) = &r.value {
                    self.expr(v, scope, ctx);
                }
            }
            Stmt::TypeAlias(t) => {
                self.bind(&t.name, BindKind::TypeAlias, scope, t.range, top);
                let mut params = Vec::new();
                for p in &t.params {
                    if !p.name.is_empty() {
                        params.push(self.binding(&p.name, p.range, BindKind::TypeParam, scope, t.range, false));
                    }
                }
                let h = ix(self.a.headers.len());
                self.a.headers.push(params);
                if let Some(v) = &t.value {
                    self.expr(v, scope, ctx.ty(Some(h)));
                }
            }
            Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Error(_) => {}
        }
    }

    fn def(&mut self, d: &DefStmt, scope: u32, top: bool, ctx: Ctx) {
        self.bind(&d.name, BindKind::Def, scope, d.range, top);
        let name = (!d.name.name.is_empty()).then(|| d.name.name.clone());
        let ds = self.new_scope(ScopeKind::Def, d.range, Some(scope), name);
        let tparams: Vec<u32> = d
            .type_params
            .iter()
            .filter(|p| !p.name.is_empty())
            .map(|p| self.binding(&p.name, p.range, BindKind::TypeParam, ds, d.range, false))
            .collect();
        let h = ix(self.a.headers.len());
        self.a.headers.push(tparams.clone());
        self.params(&d.params, ds, scope, d.range, Some(h), ctx);
        if let Some(r) = &d.ret {
            self.expr(r, scope, ctx.ty(Some(h)));
        }
        self.block(&d.body, ds, ctx);
        for t in tparams {
            self.order(ds, t);
        }
    }

    fn params(&mut self, params: &[Param], inner: u32, outer: u32, site: TextRange, header: Option<u32>, ctx: Ctx) {
        for p in params {
            if let Some(n) = &p.name {
                self.bind(n, BindKind::Param(p.kind), inner, site, false);
            }
            if let Some(t) = &p.ty {
                self.expr(t, outer, ctx.ty(header));
            }
            if let Some(dv) = &p.default {
                self.expr(dv, outer, ctx.value());
            }
        }
    }

    /// Binds the names of an assignment / loop target; qualified and subscripted targets are reads.
    #[allow(clippy::too_many_arguments)]
    fn target(
        &mut self,
        e: &Expr,
        kind: BindKind,
        scope: u32,
        site: TextRange,
        top: bool,
        for_ix: Option<u32>,
        ctx: Ctx,
    ) {
        match e {
            Expr::Ident(i) => {
                if i.name == "_" || i.name.is_empty() {
                    return;
                }
                if let Some(id) = self.bind(i, kind, scope, site, top)
                    && let Some(b) = self.a.bindings.get_mut(id as usize)
                {
                    b.for_ix = for_ix;
                }
            }
            Expr::Paren(inner, _) => self.target(inner, kind, scope, site, top, for_ix, ctx),
            Expr::Tuple(t) => {
                for x in &t.elems {
                    self.target(x, kind, scope, site, top, for_ix, ctx);
                }
            }
            Expr::List(l) => {
                for x in &l.elems {
                    self.target(x, kind, scope, site, top, for_ix, ctx);
                }
            }
            Expr::Star(s) => {
                if let Some(x) = &s.expr {
                    self.target(x, kind, scope, site, top, for_ix, ctx);
                }
            }
            other => self.expr(other, scope, ctx.value()),
        }
    }

    fn comp(&mut self, c: &Comp, scope: u32, ctx: Ctx) {
        let cs = self.new_scope(ScopeKind::Comp, c.range, Some(scope), None);
        let inner = Ctx { in_comp: true, ..ctx.value() };
        for (i, cl) in c.clauses.iter().enumerate() {
            match cl {
                CompClause::For { target, iter, .. } => {
                    // The first clause's iterable resolves in the enclosing scope.
                    let iter_scope = if i == 0 { scope } else { cs };
                    if let Some(it) = iter {
                        self.expr(it, iter_scope, inner);
                    }
                    if let Some(t) = target {
                        self.target(t, BindKind::Comp, cs, c.range, false, None, inner);
                    }
                }
                CompClause::If { cond, .. } => {
                    if let Some(x) = cond {
                        self.expr(x, cs, inner);
                    }
                }
            }
        }
        if let Some(e) = &c.element {
            self.expr(e, cs, inner);
        }
        if let Some(v) = &c.value {
            self.expr(v, cs, inner);
        }
    }

    /// Walks an expression with an explicit work list (operator and postfix chains may be ~1000 deep; the wasm
    /// stack is 1 MiB).
    fn expr(&mut self, e: &Expr, scope: u32, ctx: Ctx) {
        let mut work: Vec<(&Expr, u32, Ctx)> = vec![(e, scope, ctx)];
        while let Some((e, scope, ctx)) = work.pop() {
            match e {
                Expr::Ident(i) => self.read(i, scope, ctx),
                Expr::List(l) => work.extend(l.elems.iter().map(|x| (x, scope, ctx))),
                Expr::Tuple(t) => work.extend(t.elems.iter().map(|x| (x, scope, ctx))),
                Expr::Dict(d) => {
                    for en in &d.entries {
                        work.push((&en.key, scope, ctx));
                        if let Some(v) = &en.value {
                            work.push((v, scope, ctx));
                        }
                    }
                }
                Expr::Paren(inner, _) => work.push((inner, scope, ctx)),
                Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => self.comp(c, scope, ctx),
                Expr::Call(c) => {
                    work.push((&c.callee, scope, ctx));
                    work.extend(c.args.iter().map(|a| (a.value(), scope, ctx)));
                }
                Expr::Dot(d) => match d.object.as_ref() {
                    Expr::Ident(i) => self.read_flagged(i, scope, ctx, true),
                    other => work.push((other, scope, ctx)),
                },
                Expr::Index(i) => {
                    work.push((&i.object, scope, ctx));
                    if let Some(x) = &i.index {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Slice(s) => {
                    work.push((&s.object, scope, ctx));
                    for x in [&s.start, &s.stop, &s.step].into_iter().flatten() {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Unary(u) => {
                    if let Some(x) = &u.operand {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Binary(b) => {
                    work.push((&b.lhs, scope, ctx));
                    if let Some(x) = &b.rhs {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Cond(c) => {
                    work.push((&c.then, scope, ctx));
                    for x in [&c.cond, &c.else_].into_iter().flatten() {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Lambda(l) => {
                    let ls = self.new_scope(ScopeKind::Lambda, l.range, Some(scope), None);
                    self.params(&l.params, ls, scope, l.range, None, ctx);
                    if let Some(b) = &l.body {
                        work.push((b, ls, ctx.value()));
                    }
                }
                Expr::Star(s) => {
                    if let Some(x) = &s.expr {
                        work.push((x, scope, ctx));
                    }
                }
                Expr::Int(_)
                | Expr::Float(_)
                | Expr::Str(_)
                | Expr::Bytes(_)
                | Expr::Bool(_)
                | Expr::None_(_)
                | Expr::Ellipsis(_)
                | Expr::Error(_) => {}
            }
        }
    }
}

/// `usize` → `u32` (all counts are bounded by the text length, which is < 4 GiB).
pub(crate) fn ix(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn resolve_all(a: &mut Analysis) {
    let mut targets = Vec::with_capacity(a.refs.len());
    let mut firsts = Vec::new();
    for r in &a.refs {
        match r.own {
            None => targets.push(a.lookup(&r.name, r.range.start, r.scope, r.in_type, r.header, None)),
            Some(own) => {
                targets.push(None);
                // HG `StarlarkLocalVariableReference.resolve` on a binding: an earlier binding in the same scope.
                let Some(b) = a.bindings.get(own as usize) else { continue };
                if matches!(b.kind, BindKind::Assign | BindKind::TypeDecl | BindKind::For | BindKind::Comp)
                    && let Some(f) = a.lookup(&r.name, r.range.start, b.scope, false, None, Some(own))
                    && let Some(fb) = a.bindings.get(f as usize)
                    && fb.scope == b.scope
                    && fb.range.start <= b.range.start
                {
                    firsts.push((own, f));
                }
            }
        }
    }
    for (r, t) in a.refs.iter_mut().zip(targets) {
        r.target = t;
    }
    for (own, f) in firsts {
        if let Some(b) = a.bindings.get_mut(own as usize) {
            b.first = Some(f);
        }
    }
}

impl Analysis {
    /// The file kind given to [`crate::analyze`].
    pub(crate) fn file_kind(&self) -> FileKind {
        self.kind.unwrap_or(FileKind::Extension)
    }

    pub(crate) fn binding(&self, id: u32) -> Option<&Binding> {
        self.bindings.get(id as usize)
    }

    pub(crate) fn scope(&self, id: u32) -> Option<&Scope> {
        self.scopes.get(id as usize)
    }

    /// HG `SearchUtils.searchInFile` + `StarlarkResolveProcessor` (first match), without following loads.
    pub(crate) fn lookup(
        &self,
        name: &str,
        offset: u32,
        scope: u32,
        in_type: bool,
        header: Option<u32>,
        exclude: Option<u32>,
    ) -> Option<u32> {
        let ok = |id: u32| -> bool {
            Some(id) != exclude && self.binding(id).is_some_and(|b| b.name == name && (in_type || b.is_value()))
        };
        if let Some(h) = header.and_then(|h| self.headers.get(h as usize))
            && let Some(&id) = h.iter().find(|&&id| ok(id))
        {
            return Some(id);
        }
        let mut cur = Some(scope);
        let mut guard = 0;
        while let Some(si) = cur {
            guard += 1;
            if guard > self.scopes.len() + 1 {
                break;
            }
            let sc = self.scope(si)?;
            if let Some(cands) = sc.by_name.get(name) {
                if matches!(sc.kind, ScopeKind::File | ScopeKind::Def) {
                    // Enclosing `for` loops first, innermost first: bindings in the loop body, then its variables.
                    let mut fors: Vec<(u32, &ForInfo)> = self
                        .fors
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.scope == si && !f.body.is_empty() && f.body.contains_inclusive(offset))
                        .map(|(i, f)| (ix(i), f))
                        .collect();
                    fors.sort_by_key(|(_, f)| f.stmt.len());
                    for (fi, f) in &fors {
                        let in_body = cands.iter().copied().find(|&id| {
                            ok(id)
                                && self
                                    .binding(id)
                                    .is_some_and(|b| f.body.contains_range(b.range) && self.for_var_visible(b, offset))
                        });
                        if in_body.is_some() {
                            return in_body;
                        }
                        let var = cands
                            .iter()
                            .copied()
                            .find(|&id| ok(id) && self.binding(id).is_some_and(|b| b.for_ix == Some(*fi)));
                        if var.is_some() {
                            return var;
                        }
                    }
                }
                // Comprehension targets are visible from the element expression and after themselves (HG
                // `isBoundByEnclosingComprehension`).
                let comp_ok = |b: &Binding| match sc.comp_first {
                    Some(first) if sc.kind == ScopeKind::Comp => offset < first || b.range.start < offset,
                    _ => true,
                };
                let found = cands.iter().copied().find(|&id| {
                    ok(id) && self.binding(id).is_some_and(|b| self.for_var_visible(b, offset) && comp_ok(b))
                });
                if found.is_some() {
                    return found;
                }
            }
            cur = sc.parent;
        }
        None
    }

    /// A `for` variable is visible from outside its loop only after the loop (HG).
    fn for_var_visible(&self, b: &Binding, offset: u32) -> bool {
        match b.for_ix.and_then(|f| self.fors.get(f as usize)) {
            Some(f) => offset > f.stmt.end || (!f.body.is_empty() && f.body.contains_inclusive(offset)),
            None => true,
        }
    }

    /// The name occurrence containing `offset` (a caret right after a name counts).
    pub(crate) fn ref_at(&self, offset: u32) -> Option<&Ref> {
        let i = self.refs.partition_point(|r| r.range.end < offset);
        self.refs.get(i..)?.iter().take_while(|r| r.range.start <= offset).find(|r| r.range.contains_inclusive(offset))
    }

    /// The canonical binding of a binding (an earlier binding it re-binds, transitively).
    pub(crate) fn canon(&self, mut id: u32) -> u32 {
        for _ in 0..16 {
            match self.binding(id).and_then(|b| b.first) {
                Some(f) if f != id => id = f,
                _ => break,
            }
        }
        id
    }

    /// The symbol (canonical binding) an occurrence stands for.
    pub(crate) fn symbol_of(&self, r: &Ref) -> Option<u32> {
        r.own.or(r.target).map(|b| self.canon(b))
    }

    /// Every occurrence `(range, is_binding)` of a symbol, in source order.
    pub(crate) fn occurrences(&self, sym: u32) -> Vec<(TextRange, bool)> {
        self.refs.iter().filter(|r| self.symbol_of(r) == Some(sym)).map(|r| (r.range, r.own.is_some())).collect()
    }

    /// Reads (non-binding occurrences) resolving to exactly `id`.
    pub(crate) fn reads_of(&self, id: u32) -> impl Iterator<Item = &Ref> {
        self.refs.iter().filter(move |r| r.own.is_none() && r.target == Some(id))
    }

    /// Innermost scope whose range contains `offset`.
    pub(crate) fn scope_at(&self, offset: u32) -> u32 {
        let mut best = 0u32;
        let mut best_len = u32::MAX;
        for (i, s) in self.scopes.iter().enumerate() {
            if s.range.contains_inclusive(offset) && s.range.len() <= best_len {
                best = ix(i);
                best_len = s.range.len();
            }
        }
        best
    }

    /// Names visible at `offset` (HG `StarlarkCompletionProcessor`): `(name, binding)` innermost first, deduplicated.
    pub(crate) fn visible_names(&self, scope: u32, offset: u32) -> Vec<(String, u32)> {
        let mut out: Vec<(String, u32)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cur = Some(scope);
        while let Some(si) = cur {
            let Some(sc) = self.scope(si) else { break };
            let mut names: Vec<(&String, &Vec<u32>)> = sc.by_name.iter().collect();
            names.sort_by_key(|(n, _)| n.as_str());
            for (n, ids) in names {
                let visible = ids
                    .iter()
                    .copied()
                    .find(|&id| self.binding(id).is_some_and(|b| b.is_value() && self.for_var_visible(b, offset)));
                if let Some(id) = visible
                    && seen.insert(n.clone())
                {
                    out.push((n.clone(), id));
                }
            }
            cur = sc.parent;
        }
        out
    }

    /// Top-level bindings by name (first one wins), for lookups from other files (HG `searchInFile(file, …)`).
    pub(crate) fn top_level(&self, name: &str) -> Option<u32> {
        self.scope(0)?
            .by_name
            .get(name)?
            .iter()
            .copied()
            .find(|&id| self.binding(id).is_some_and(|b| b.for_ix.is_none()))
    }
}
