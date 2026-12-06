//! Goldens over `fixtures/editor/starlark/*` (`UPDATE_GOLDEN=1` rewrites them).
use crate::ast::*;
use crate::{FileKind, Parse, folding, highlight, outline, parse};
use gd_core::golden::assert_golden;
use gd_core::{LineIndex, TextRange};
use std::fmt::Write;

const DIR: &str = "../../fixtures/editor/starlark";

fn rr(r: TextRange) -> String {
    format!("{}..{}", r.start, r.end)
}

struct Dumper<'a> {
    text: &'a str,
    out: String,
}

impl Dumper<'_> {
    fn line(&mut self, depth: usize, s: &str) {
        let _ = writeln!(self.out, "{}{}", "  ".repeat(depth), s);
    }

    fn opt(&mut self, d: usize, label: &str, e: Option<&Expr>) {
        if let Some(e) = e {
            self.line(d, label);
            self.expr(d + 1, e);
        }
    }

    fn block(&mut self, d: usize, label: &str, b: &[Stmt]) {
        self.line(d, label);
        for s in b {
            self.stmt(d + 1, s);
        }
    }

    fn params(&mut self, d: usize, ps: &[Param]) {
        for p in ps {
            let name = p.name.as_ref().map_or("", |n| n.name.as_str());
            self.line(d, &format!("Param {:?} {name} {}", p.kind, rr(p.range)));
            self.opt(d + 1, "type:", p.ty.as_ref());
            self.opt(d + 1, "default:", p.default.as_ref());
        }
    }

    fn stmt(&mut self, d: usize, s: &Stmt) {
        let r = rr(s.range());
        match s {
            Stmt::Expr(e) => {
                self.line(d, &format!("ExprStmt {r}"));
                self.expr(d + 1, &e.expr);
            }
            Stmt::Assign(a) => {
                self.line(d, &format!("Assign {r}"));
                for t in &a.targets {
                    self.opt(d + 1, "target:", Some(t));
                }
                self.opt(d + 1, "type:", a.ty.as_ref());
                self.opt(d + 1, "value:", a.value.as_ref());
            }
            Stmt::AugAssign(a) => {
                self.line(d, &format!("AugAssign {:?} {r}", &self.text[a.op.as_usize()]));
                self.opt(d + 1, "target:", Some(&a.target));
                self.opt(d + 1, "type:", a.ty.as_ref());
                self.opt(d + 1, "value:", a.value.as_ref());
            }
            Stmt::TypeDecl(t) => {
                self.line(d, &format!("TypeDecl {} {r}", t.name.name));
                self.expr(d + 1, &t.ty);
            }
            Stmt::Load(l) => {
                let module = l.module.as_ref().map_or("<missing>".to_string(), |m| format!("{:?}", m.value));
                let syms: Vec<String> = l
                    .symbols
                    .iter()
                    .map(|s| match &s.local {
                        Some(local) => format!("{}={:?}", local.name, s.name.value),
                        None => format!("{:?}", s.name.value),
                    })
                    .collect();
                self.line(d, &format!("Load {module} [{}] {r}", syms.join(", ")));
            }
            Stmt::Def(f) => {
                let tps: Vec<&str> = f.type_params.iter().map(|t| t.name.as_str()).collect();
                self.line(d, &format!("Def {} [{}] {r}", f.name.name, tps.join(", ")));
                self.params(d + 1, &f.params);
                self.opt(d + 1, "returns:", f.ret.as_ref());
                self.block(d + 1, "body:", &f.body);
            }
            Stmt::If(i) => {
                self.line(d, &format!("If {r}"));
                self.opt(d + 1, "cond:", i.cond.as_ref());
                self.block(d + 1, "then:", &i.then);
                for (c, b) in &i.elifs {
                    self.opt(d + 1, "elif:", c.as_ref());
                    self.block(d + 1, "then:", b);
                }
                if let Some(b) = &i.else_ {
                    self.block(d + 1, "else:", b);
                }
            }
            Stmt::For(f) => {
                self.line(d, &format!("For {r}"));
                self.opt(d + 1, "target:", f.target.as_ref());
                self.opt(d + 1, "iter:", f.iter.as_ref());
                self.block(d + 1, "body:", &f.body);
            }
            Stmt::Return(ret) => {
                self.line(d, &format!("Return {r}"));
                self.opt(d + 1, "value:", ret.value.as_ref());
            }
            Stmt::Pass(_) => self.line(d, &format!("Pass {r}")),
            Stmt::Break(_) => self.line(d, &format!("Break {r}")),
            Stmt::Continue(_) => self.line(d, &format!("Continue {r}")),
            Stmt::TypeAlias(t) => {
                let ps: Vec<&str> = t.params.iter().map(|p| p.name.as_str()).collect();
                self.line(d, &format!("TypeAlias {} [{}] {r}", t.name.name, ps.join(", ")));
                self.opt(d + 1, "value:", t.value.as_ref());
            }
            Stmt::Error(e) => self.line(d, &format!("Error {:?} {r}", e.message)),
        }
    }

    fn expr(&mut self, d: usize, e: &Expr) {
        let r = rr(e.range());
        match e {
            Expr::Ident(i) => self.line(d, &format!("Ident {} {r}", i.name)),
            Expr::Int(l) => self.line(d, &format!("Int {} {r}", l.text)),
            Expr::Float(l) => self.line(d, &format!("Float {} {r}", l.text)),
            Expr::Bool(l) => self.line(d, &format!("Bool {} {r}", l.text)),
            Expr::Str(s) | Expr::Bytes(s) => {
                let kind = if matches!(e, Expr::Bytes(_)) { "Bytes" } else { "Str" };
                let flags = format!(
                    "{}{}{}",
                    if s.raw { " raw" } else { "" },
                    if s.triple { " triple" } else { "" },
                    if s.terminated { "" } else { " unterminated" }
                );
                self.line(d, &format!("{kind} {:?}{flags} {r} content {}", s.value, rr(s.content_range)));
            }
            Expr::None_(_) => self.line(d, &format!("None {r}")),
            Expr::Ellipsis(_) => self.line(d, &format!("Ellipsis {r}")),
            Expr::List(l) => {
                self.line(d, &format!("List {r}"));
                l.elems.iter().for_each(|x| self.expr(d + 1, x));
            }
            Expr::Tuple(t) => {
                self.line(d, &format!("Tuple {r}"));
                t.elems.iter().for_each(|x| self.expr(d + 1, x));
            }
            Expr::Dict(dict) => {
                self.line(d, &format!("Dict {r}"));
                for en in &dict.entries {
                    let label = if en.double_star { "Entry **" } else { "Entry" };
                    self.line(d + 1, &format!("{label} {}", rr(en.range)));
                    self.expr(d + 2, &en.key);
                    if let Some(v) = &en.value {
                        self.expr(d + 2, v);
                    }
                }
            }
            Expr::Paren(inner, _) => {
                self.line(d, &format!("Paren {r}"));
                self.expr(d + 1, inner);
            }
            Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => {
                let kind = match e {
                    Expr::ListComp(_) => "ListComp",
                    Expr::DictComp(_) => "DictComp",
                    _ => "Generator",
                };
                self.line(d, &format!("{kind} {r}"));
                self.opt(d + 1, "element:", c.element.as_deref());
                self.opt(d + 1, "value:", c.value.as_deref());
                for cl in &c.clauses {
                    match cl {
                        CompClause::For { target, iter, range } => {
                            self.line(d + 1, &format!("for {}", rr(*range)));
                            self.opt(d + 2, "target:", target.as_ref());
                            self.opt(d + 2, "iter:", iter.as_ref());
                        }
                        CompClause::If { cond, range } => {
                            self.line(d + 1, &format!("if {}", rr(*range)));
                            self.opt(d + 2, "cond:", cond.as_ref());
                        }
                    }
                }
            }
            Expr::Call(c) => {
                let rp = c.rparen.map_or("missing".to_string(), rr);
                self.line(d, &format!("Call {r} ( {} ) {rp}", rr(c.lparen)));
                self.expr(d + 1, &c.callee);
                for a in &c.args {
                    match a {
                        Arg::Positional(v) => {
                            self.line(d + 1, &format!("Arg {}", rr(a.range())));
                            self.expr(d + 2, v);
                        }
                        Arg::Named { name, value, range } => {
                            self.line(d + 1, &format!("Named {} {}", name.name, rr(*range)));
                            self.expr(d + 2, value);
                        }
                        Arg::Star(v, range) | Arg::StarStar(v, range) => {
                            let stars = if matches!(a, Arg::Star(..)) { "*" } else { "**" };
                            self.line(d + 1, &format!("Arg {stars} {}", rr(*range)));
                            self.expr(d + 2, v);
                        }
                    }
                }
            }
            Expr::Dot(dot) => {
                let name = dot.name.as_ref().map_or("<missing>", |n| n.name.as_str());
                self.line(d, &format!("Dot .{name} {r}"));
                self.expr(d + 1, &dot.object);
            }
            Expr::Index(i) => {
                self.line(d, &format!("Index {r}"));
                self.expr(d + 1, &i.object);
                self.opt(d + 1, "index:", i.index.as_deref());
            }
            Expr::Slice(s) => {
                self.line(d, &format!("Slice {r}"));
                self.expr(d + 1, &s.object);
                self.opt(d + 1, "start:", s.start.as_deref());
                self.opt(d + 1, "stop:", s.stop.as_deref());
                self.opt(d + 1, "step:", s.step.as_deref());
            }
            Expr::Unary(u) => {
                self.line(d, &format!("Unary {:?} {r}", u.op));
                if let Some(o) = &u.operand {
                    self.expr(d + 1, o);
                }
            }
            Expr::Binary(b) => {
                self.line(d, &format!("Binary {} {r}", b.op.as_str()));
                self.expr(d + 1, &b.lhs);
                if let Some(o) = &b.rhs {
                    self.expr(d + 1, o);
                }
            }
            Expr::Cond(c) => {
                self.line(d, &format!("Cond {r}"));
                self.expr(d + 1, &c.then);
                self.opt(d + 1, "if:", c.cond.as_deref());
                self.opt(d + 1, "else:", c.else_.as_deref());
            }
            Expr::Lambda(l) => {
                self.line(d, &format!("Lambda {r}"));
                self.params(d + 1, &l.params);
                self.opt(d + 1, "body:", l.body.as_deref());
            }
            Expr::Star(s) => {
                self.line(d, &format!("Star {r}"));
                if let Some(o) = &s.expr {
                    self.expr(d + 1, o);
                }
            }
            Expr::Error(err) => self.line(d, &format!("Error {:?} {r}", err.message)),
        }
    }
}

fn dump_ast(p: &Parse, text: &str) -> String {
    let mut d = Dumper { text, out: String::new() };
    for s in &p.file.stmts {
        d.stmt(0, s);
    }
    for e in &p.errors {
        let _ = writeln!(d.out, "error {}: {}", rr(e.range), e.message);
    }
    d.out
}

fn dump_highlights(text: &str) -> String {
    let mut out = String::new();
    for h in highlight::highlights(text) {
        let _ = writeln!(out, "{} {} {:?}", rr(h.range), h.kind.as_sdk_str(), &text[h.range.as_usize()]);
    }
    out
}

fn dump_outline(p: &Parse, kind: FileKind, text: &str) -> String {
    let mut out = String::new();
    for o in outline::outline(p, kind, text) {
        let detail = o.detail.map(|d| format!(" [{d}]")).unwrap_or_default();
        let _ = writeln!(out, "{} {}{detail} {} name {}", o.kind, o.name, rr(o.range), rr(o.name_range));
    }
    out
}

fn dump_folds(p: &Parse, text: &str) -> String {
    let mut out = String::new();
    for f in folding::folds(p, text, &LineIndex::new(text)) {
        let _ = writeln!(out, "{}-{} {}", f.start_line, f.end_line, f.kind.as_sdk_str());
    }
    out
}

#[test]
fn editor_goldens() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(DIR);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".bzl") || n.ends_with(".BUILD"))
        .collect();
    names.sort();
    assert!(names.len() >= 3, "{names:?}");
    for name in names {
        let text = std::fs::read_to_string(dir.join(&name)).unwrap();
        let kind = if name.ends_with(".BUILD") { FileKind::Build } else { crate::file_kind(&name) };
        let p = parse(&text);
        assert_golden(&format!("{DIR}/{name}.ast.txt"), &dump_ast(&p, &text));
        assert_golden(&format!("{DIR}/{name}.highlights.txt"), &dump_highlights(&text));
        assert_golden(&format!("{DIR}/{name}.outline.txt"), &dump_outline(&p, kind, &text));
        assert_golden(&format!("{DIR}/{name}.folds.txt"), &dump_folds(&p, &text));
        if name != "broken.bzl" {
            assert!(p.errors.is_empty(), "{name}: {:?}", p.errors);
        }
    }
}
