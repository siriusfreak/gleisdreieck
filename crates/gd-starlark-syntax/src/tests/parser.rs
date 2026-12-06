//! Parser unit tests: tree shapes, ranges, values and error messages.
use crate::ast::*;
use crate::{SyntaxError, parse};
use gd_core::TextRange;

fn r(s: u32, e: u32) -> TextRange {
    TextRange::new(s, e)
}

fn ok(text: &str) -> File {
    let p = parse(text);
    assert!(p.errors.is_empty(), "{text:?}: {:?}", p.errors);
    p.file
}

fn errors(text: &str) -> Vec<SyntaxError> {
    parse(text).errors
}

fn messages(text: &str) -> Vec<String> {
    errors(text).into_iter().map(|e| e.message).collect()
}

fn expr(text: &str) -> Expr {
    let f = ok(text);
    match f.stmts.into_iter().next() {
        Some(Stmt::Expr(e)) => e.expr,
        other => panic!("not an expression statement: {other:?}"),
    }
}

/// Compact rendering of an expression for precedence tests.
fn show(e: &Expr) -> String {
    match e {
        Expr::Ident(i) => i.name.clone(),
        Expr::Int(l) | Expr::Float(l) | Expr::Bool(l) => l.text.clone(),
        Expr::Str(s) => format!("{:?}", s.value),
        Expr::Binary(b) => {
            format!("({} {} {})", show(&b.lhs), b.op.as_str(), b.rhs.as_deref().map_or("?".to_string(), show))
        }
        Expr::Unary(u) => {
            let op = match u.op {
                UnaryOp::Not => "not ",
                UnaryOp::Neg => "-",
                UnaryOp::Pos => "+",
                UnaryOp::Invert => "~",
            };
            format!("({op}{})", u.operand.as_deref().map_or("?".to_string(), show))
        }
        Expr::Cond(c) => format!(
            "({} if {} else {})",
            show(&c.then),
            c.cond.as_deref().map_or("?".into(), show),
            c.else_.as_deref().map_or("?".into(), show)
        ),
        Expr::Call(c) => format!("{}({})", show(&c.callee), c.args.len()),
        Expr::Dot(d) => format!("{}.{}", show(&d.object), d.name.as_ref().map_or("?", |n| n.name.as_str())),
        Expr::Tuple(t) => format!("tuple[{}]", t.elems.iter().map(show).collect::<Vec<_>>().join(", ")),
        Expr::Paren(i, _) => format!("paren[{}]", show(i)),
        Expr::Star(s) => format!("*{}", s.expr.as_deref().map_or("?".into(), show)),
        other => format!("<{other:?}>"),
    }
}

#[test]
fn assignment_ranges_and_values() {
    let f = ok("x = 1\n");
    assert_eq!(f.range, r(0, 6));
    let Stmt::Assign(a) = &f.stmts[0] else { panic!() };
    assert_eq!(a.range, r(0, 5));
    assert_eq!(a.targets.len(), 1);
    assert_eq!(a.targets[0], Expr::Ident(Ident { name: "x".into(), range: r(0, 1) }));
    assert_eq!(a.value, Some(Expr::Int(Literal { text: "1".into(), range: r(4, 5) })));
    assert!(a.ty.is_none());

    let f = ok("a, *b = x");
    let Stmt::Assign(a) = &f.stmts[0] else { panic!() };
    assert_eq!(show(&a.targets[0]), "tuple[a, *b]");

    let f = ok("x: int = 1\ny: str\nz += 2");
    assert!(matches!(&f.stmts[0], Stmt::Assign(AssignStmt { ty: Some(_), value: Some(_), .. })));
    let Stmt::TypeDecl(t) = &f.stmts[1] else { panic!() };
    assert_eq!(t.name.name, "y");
    assert_eq!(show(&t.ty), "str");
    let Stmt::AugAssign(au) = &f.stmts[2] else { panic!() };
    assert_eq!(au.op, r(20, 22));
    assert_eq!(show(&au.target), "z");
}

#[test]
fn build_file_shapes() {
    let text = "load(\"@rules_cc//cc:defs.bzl\", \"cc_library\", my = \"macro\")\n\ncc_library(\n    name = \"lib\",\n    srcs = glob([\"*.cc\"]),\n    deps = [\":a\", \"//b\"],\n)\n";
    let f = ok(text);
    let Stmt::Load(l) = &f.stmts[0] else { panic!() };
    let m = l.module.as_ref().unwrap();
    assert_eq!(m.value, "@rules_cc//cc:defs.bzl");
    assert_eq!(&text[m.content_range.as_usize()], "@rules_cc//cc:defs.bzl");
    assert_eq!(&text[m.range.as_usize()], "\"@rules_cc//cc:defs.bzl\"");
    assert_eq!(l.symbols.len(), 2);
    assert_eq!(l.symbols[0].local_name(), "cc_library");
    assert_eq!(l.symbols[1].local.as_ref().unwrap().name, "my");
    assert_eq!(l.symbols[1].name.value, "macro");
    assert_eq!(l.symbols[1].local_name(), "my");
    let Stmt::Expr(es) = &f.stmts[1] else { panic!() };
    let Expr::Call(c) = &es.expr else { panic!() };
    assert_eq!(show(&c.callee), "cc_library");
    assert_eq!(&text[c.lparen.as_usize()], "(");
    assert_eq!(&text[c.rparen.unwrap().as_usize()], ")");
    assert_eq!(&text[c.range.as_usize()], text[text.find("cc_library(\n").unwrap()..].trim_end());
    assert_eq!(c.args.len(), 3);
    let names: Vec<&str> = c.args.iter().filter_map(|a| a.name()).map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["name", "srcs", "deps"]);
    assert_eq!(&text[c.args[0].range().as_usize()], "name = \"lib\"");
}

#[test]
fn def_with_all_parameter_kinds() {
    let text = "def f[T](a, b: int = 1, *args: T, c, **kw) -> list[T]:\n    \"\"\"Doc.\"\"\"\n    return a\n";
    let f = ok(text);
    let Stmt::Def(d) = &f.stmts[0] else { panic!() };
    assert_eq!(d.name.name, "f");
    assert_eq!(d.name.range, r(4, 5));
    assert_eq!(d.type_params.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["T"]);
    let kinds: Vec<ParamKind> = d.params.iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        [ParamKind::Mandatory, ParamKind::Optional, ParamKind::Varargs, ParamKind::Mandatory, ParamKind::Kwargs]
    );
    assert_eq!(d.params[1].name.as_ref().unwrap().name, "b");
    assert_eq!(show(d.params[1].ty.as_ref().unwrap()), "int");
    assert_eq!(show(d.params[1].default.as_ref().unwrap()), "1");
    assert_eq!(&text[d.params[1].range.as_usize()], "b: int = 1");
    assert_eq!(&text[d.params[2].range.as_usize()], "*args: T");
    assert!(d.ret.is_some());
    assert_eq!(&text[d.colon.unwrap().as_usize()], ":");
    assert_eq!(d.body.len(), 2);
    assert_eq!(d.range, r(0, text.trim_end().len() as u32));
    let f = ok("def g(*, a):\n    pass\n");
    let Stmt::Def(d) = &f.stmts[0] else { panic!() };
    assert_eq!(d.params[0].kind, ParamKind::KwOnlyMarker);
    assert!(d.params[0].name.is_none());
}

#[test]
fn compound_statements() {
    let f = ok("if a:\n    x\nelif b:\n    y\nelif c: z\nelse:\n    w\n    v\nfor k, v in d.items():\n    pass\n");
    let Stmt::If(i) = &f.stmts[0] else { panic!() };
    assert_eq!(show(i.cond.as_ref().unwrap()), "a");
    assert_eq!(i.then.len(), 1);
    assert_eq!(i.elifs.len(), 2);
    assert_eq!(i.else_.as_ref().unwrap().len(), 2);
    let Stmt::For(fo) = &f.stmts[1] else { panic!() };
    assert_eq!(show(fo.target.as_ref().unwrap()), "tuple[k, v]");
    assert_eq!(show(fo.iter.as_ref().unwrap()), "d.items(0)");
    // Nested blocks and dedent to an outer level.
    let f = ok("def f():\n    for x in y:\n        if x:\n            break\n        continue\n    return\nz = 1\n");
    assert_eq!(f.stmts.len(), 2);
    let Stmt::Def(d) = &f.stmts[0] else { panic!() };
    assert_eq!(d.body.len(), 2);
    // Semicolons.
    assert_eq!(ok("a = 1; b = 2;\nif x: a; b\n").stmts.len(), 3);
}

#[test]
fn precedence() {
    let cases = [
        ("a or b and c", "(a or (b and c))"),
        ("not a == b", "(not (a == b))"),
        ("not x in y", "(not (x in y))"),
        ("a not in b", "(a not in b)"),
        ("a + b * c", "(a + (b * c))"),
        ("a - b - c", "((a - b) - c)"),
        ("-a ** b", "(-(a ** b))"),
        ("a ** -b", "(a ** (-b))"),
        ("a | b ^ c & d", "(a | (b ^ (c & d)))"),
        ("a << b + c", "(a << (b + c))"),
        ("a < b < c", "((a < b) < c)"),
        ("x if a else y if b else z", "(x if a else (y if b else z))"),
        ("a // b % c / d", "(((a // b) % c) / d)"),
        ("~a.b(c)", "(~a.b(1))"),
        ("1, 2", "tuple[1, 2]"),
        ("(1)", "paren[1]"),
        ("(1,)", "paren[tuple[1]]"),
    ];
    for (text, want) in cases {
        assert_eq!(show(&expr(text)), want, "{text}");
    }
}

#[test]
fn collections_and_comprehensions() {
    assert!(matches!(expr("()"), Expr::Tuple(TupleExpr { ref elems, range }) if elems.is_empty() && range == r(0, 2)));
    let Expr::List(l) = expr("[1, 2,]") else { panic!() };
    assert_eq!(l.elems.len(), 2);
    assert_eq!(l.range, r(0, 7));
    let Expr::Dict(d) = expr("{\"a\": 1, **b}") else { panic!() };
    assert_eq!(d.entries.len(), 2);
    assert!(!d.entries[0].double_star && d.entries[0].value.is_some());
    assert!(d.entries[1].double_star && d.entries[1].value.is_none());
    assert_eq!(show(&d.entries[1].key), "b");
    let Expr::ListComp(c) = expr("[x for x in a if x for y in b]") else { panic!() };
    assert_eq!(c.range, r(0, 30));
    assert_eq!(c.clauses.len(), 3);
    assert!(matches!(c.clauses[1], CompClause::If { .. }));
    let Expr::DictComp(c) = expr("{k: v for k, v in d}") else { panic!() };
    assert_eq!(show(c.element.as_ref().unwrap()), "k");
    assert_eq!(show(c.value.as_ref().unwrap()), "v");
    assert!(matches!(expr("(x for x in a)"), Expr::Generator(_)));
}

#[test]
fn postfix_and_slices() {
    let Expr::Slice(s) = expr("x[1:2:3]") else { panic!() };
    assert!(s.start.is_some() && s.stop.is_some() && s.step.is_some());
    let Expr::Slice(s) = expr("x[::2]") else { panic!() };
    assert!(s.start.is_none() && s.stop.is_none() && s.step.is_some());
    let Expr::Slice(s) = expr("x[:]") else { panic!() };
    assert!(s.start.is_none() && s.stop.is_none() && s.step.is_none());
    let Expr::Index(i) = expr("x[i, j]") else { panic!() };
    assert_eq!(show(i.index.as_deref().unwrap()), "tuple[i, j]");
    assert_eq!(
        show(&expr("a.b(c)[d].e(f)")),
        "<Index(IndexExpr { object: Call(CallExpr { callee: Dot(DotExpr { object: Ident(Ident { name: \"a\", range: TextRange { start: 0, end: 1 } }), name: Some(Ident { name: \"b\", range: TextRange { start: 2, end: 3 } }), range: TextRange { start: 0, end: 3 } }), args: [Positional(Ident(Ident { name: \"c\", range: TextRange { start: 4, end: 5 } }))], lparen: TextRange { start: 3, end: 4 }, rparen: Some(TextRange { start: 5, end: 6 }), range: TextRange { start: 0, end: 6 } }), index: Some(Ident(Ident { name: \"d\", range: TextRange { start: 7, end: 8 } })), range: TextRange { start: 0, end: 9 } })>.e(1)"
    );
    assert_eq!(expr("a.b.c").dotted_name().as_deref(), Some("a.b.c"));
    assert_eq!(expr("a[0].c").dotted_name(), None);
    let Expr::Call(c) = expr("f(a, *b, **c, d = 1)") else { panic!() };
    assert!(matches!(c.args[1], Arg::Star(..)));
    assert!(matches!(c.args[2], Arg::StarStar(..)));
    assert!(matches!(c.args[3], Arg::Named { .. }));
}

#[test]
fn lambda_and_types() {
    let Expr::Lambda(l) = expr("lambda a, b = 1, *c, **d: a") else { panic!() };
    assert_eq!(l.params.len(), 4);
    assert_eq!(show(l.body.as_deref().unwrap()), "a");
    let f = ok("type IntList = list[int]\ntype Pair[T] = tuple[T, T]\ntype = 1\ntype(x)\n");
    let Stmt::TypeAlias(t) = &f.stmts[0] else { panic!() };
    assert_eq!(t.name.name, "IntList");
    let Stmt::TypeAlias(t) = &f.stmts[1] else { panic!() };
    assert_eq!(t.params.len(), 1);
    assert!(matches!(f.stmts[2], Stmt::Assign(_)));
    assert!(matches!(f.stmts[3], Stmt::Expr(_)));
    assert!(matches!(expr("..."), Expr::Ellipsis(_)));
}

#[test]
fn literals() {
    let Expr::Str(s) = expr("'a\\tb'") else { panic!() };
    assert_eq!(s.value, "a\tb");
    assert!(!s.raw && !s.triple && s.terminated);
    let Expr::Str(s) = expr("r\"a\\tb\"") else { panic!() };
    assert_eq!(s.value, "a\\tb");
    assert!(s.raw);
    let Expr::Bytes(b) = expr("b'x'") else { panic!() };
    assert_eq!(b.value, "x");
    // Unterminated strings are not a parser error (the `unterminated-string` inspection reports them).
    let p = parse("x = \"abc\ny = 1");
    assert!(p.errors.is_empty());
    let Stmt::Assign(a) = &p.file.stmts[0] else { panic!() };
    let Some(Expr::Str(s)) = &a.value else { panic!() };
    assert!(!s.terminated);
    assert_eq!(s.value, "abc");
    assert!(matches!(expr("None"), Expr::None_(_)));
    assert!(matches!(expr("True"), Expr::Bool(_)));
    assert!(matches!(expr("1.5"), Expr::Float(_)));
    // Byte offsets with non-ASCII text.
    let f = ok("ä = \"ö\"");
    let Stmt::Assign(a) = &f.stmts[0] else { panic!() };
    assert_eq!(a.targets[0].range(), r(0, 2));
    assert_eq!(a.value.as_ref().unwrap().range(), r(5, 9));
}

#[test]
fn crlf_and_tabs() {
    let f = ok("def f():\r\n\tif x:\r\n\t\treturn 1\r\n\treturn 2\r\n");
    let Stmt::Def(d) = &f.stmts[0] else { panic!() };
    assert_eq!(d.body.len(), 2);
}

#[test]
fn error_messages() {
    assert_eq!(messages("x ="), ["<expression> expected"]);
    assert_eq!(messages("if x\n    pass"), ["':' expected"]);
    assert_eq!(messages("def f():"), ["Indent expected"]);
    assert_eq!(messages("class C"), ["Statement expected, found class", "'C' unexpected"]);
    assert_eq!(messages("  x = 1"), ["Unexpected indent"]);
    assert_eq!(messages("if a:\n    b\n  c"), ["Unindent does not match any outer indentation level"]);
    assert_eq!(messages("; a = 1"), ["Statement expected, found ;"]);
    assert_eq!(messages("x = 1; if y: pass"), ["<statement> or end of statement expected, got 'if'"]);
    let e = errors("f(a b)");
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].message, "',' expected");
    assert_eq!(e[0].range, r(3, 3));
    let e = errors("a = b = 1");
    assert_eq!(e[0].message, "End of statement expected");
    assert_eq!(e[0].range, r(6, 9));
    assert_eq!(messages("f(x=)"), ["<expression> expected, got ')'"]);
    assert_eq!(messages("load(\"a.bzl\", 5)"), ["<string> expected, got '5'"]);
}

#[test]
fn recovery_keeps_following_statements() {
    let p = parse("cc_library(\n    name = \"a\",\n\ncc_binary(\n    name = \"b\",\n)\nx = 1\n");
    assert!(!p.errors.is_empty());
    let calls: Vec<&Stmt> = p.file.stmts.iter().filter(|s| !matches!(s, Stmt::Error(_))).collect();
    assert_eq!(calls.len(), 2, "{:?}", p.file.stmts);
    // An operand right after an expression end, at the opener's indent, ends the unclosed bracket (HG).
    let p = parse("x = foo(a\ny = 1\n");
    let Stmt::Assign(a) = &p.file.stmts[0] else { panic!() };
    let Some(Expr::Call(c)) = &a.value else { panic!() };
    assert!(c.rparen.is_none());
    assert!(matches!(p.file.stmts[1], Stmt::Assign(_)));
}

#[test]
fn walk_visits_in_source_order() {
    struct Names(Vec<String>);
    impl Visitor for Names {
        fn visit_expr(&mut self, e: &Expr) {
            if let Expr::Ident(i) = e {
                self.0.push(i.name.clone());
            }
        }
    }
    let f = ok("def f(a = b, *c: d) -> e:\n    g(h, i = j)[k:l]\n    return [m for n in o if p]\nq += {r: s, **t}\n");
    let mut v = Names(Vec::new());
    walk_file(&f, &mut v);
    assert_eq!(v.0, ["b", "d", "e", "g", "h", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t"]);
}

#[test]
fn file_kinds() {
    use crate::{FileKind, file_kind};
    let cases = [
        ("BUILD", FileKind::Build),
        ("BUILD.bazel", FileKind::Build),
        ("MODULE.bazel", FileKind::Module),
        ("deps.MODULE.bazel", FileKind::Module),
        (".MODULE.bazel", FileKind::Extension),
        ("WORKSPACE", FileKind::Workspace),
        ("WORKSPACE.bazel", FileKind::Workspace),
        ("WORKSPACE.bzlmod", FileKind::Extension),
        ("REPO.bazel", FileKind::Repo),
        ("VENDOR.bazel", FileKind::Vendor),
        ("defs.bzl", FileKind::Extension),
        ("x.star", FileKind::Extension),
        ("BUILD.tpl.bzl.template", FileKind::Extension),
        ("build", FileKind::Extension),
        ("/ws/pkg/BUILD.bazel", FileKind::Build),
        ("C:\\ws\\MODULE.bazel", FileKind::Module),
    ];
    for (name, want) in cases {
        assert_eq!(file_kind(name), want, "{name}");
    }
}
