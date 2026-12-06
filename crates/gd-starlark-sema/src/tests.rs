//! Unit tests of internal helpers (the public API is covered by the integration tests in `tests/`).

use crate::scope::BindKind;
use crate::{CallSignature, analyze, validate_call};
use gd_core::TextRange;
use gd_starlark_syntax::ast::{Expr, Stmt};
use gd_starlark_syntax::{FileKind, parse};

fn call_of(text: &str, nth: usize) -> gd_starlark_syntax::ast::CallExpr {
    let p = parse(text);
    let calls: Vec<_> = p
        .file
        .stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Expr(e) => match &e.expr {
                Expr::Call(c) => Some(c.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    calls[nth].clone()
}

#[test]
fn signature_from_def_follows_hg_info_provider() {
    let p = parse("def f(a, b = 1, *args, c, d = 2, **kw):\n    pass\n");
    let Stmt::Def(d) = &p.file.stmts[0] else { panic!() };
    let s = CallSignature::from_def(d);
    let shape: Vec<(String, bool, bool, bool)> =
        s.params.iter().map(|p| (p.name.clone(), p.required, p.positional, p.named)).collect();
    assert_eq!(
        shape,
        vec![
            ("a".into(), true, true, true),
            ("b".into(), false, true, true),
            ("args".into(), false, true, false),
            ("c".into(), true, false, true),
            ("d".into(), false, false, true),
            ("kw".into(), false, false, true),
        ]
    );
    // Bare `*` makes the following parameters keyword-only.
    let p = parse("def g(a, *, b):\n    pass\n");
    let Stmt::Def(d) = &p.file.stmts[0] else { panic!() };
    let s = CallSignature::from_def(d);
    assert!(!s.params[1].positional && s.params[1].named);
}

#[test]
fn validate_call_public_api() {
    let p = parse("def f(a, *, b):\n    pass\n");
    let Stmt::Def(d) = &p.file.stmts[0] else { panic!() };
    let sig = CallSignature::from_def(d);
    let msgs =
        |text: &str| -> Vec<String> { validate_call(&sig, &call_of(text, 0)).into_iter().map(|d| d.message).collect() };
    assert_eq!(msgs("f(1, b = 2)"), Vec::<String>::new());
    assert_eq!(msgs("f(1, 2)"), vec!["Too many positional arguments.", "Missing required argument: 'b'."]);
    assert_eq!(
        msgs("f(b = 1, 2)"),
        vec![
            "Positional argument cannot appear after named argument, *args, or **kwargs.",
            "Missing required argument: 'a'."
        ]
    );
    assert_eq!(msgs("f(*x, **y)"), Vec::<String>::new());
    assert_eq!(msgs("f(1, b = 1, b = 2)"), vec!["Duplicate named argument: 'b'."]);
    // Builtin signature: aliases and `**kwargs` never bind by name.
    let f = gd_builtins::Function {
        name: "r".into(),
        doc_html: None,
        env: gd_builtins::EnvSet::ALL,
        params: vec![gd_builtins::Param {
            name: "name".into(),
            doc_html: None,
            default: None,
            named: true,
            positional: false,
            required: true,
            aliases: vec!["n".into()],
            kind: gd_builtins::ParamKind::Normal,
        }],
        return_type: None,
        origin: gd_builtins::Origin::Bazel,
    };
    let sig = CallSignature::from_builtin(&f);
    let d = validate_call(&sig, &call_of("r(n = 1, kwargs = 2)", 0));
    assert_eq!(
        d.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
        vec!["Cannot find a parameter with name: 'kwargs'."]
    );
}

#[test]
fn analysis_bindings_and_resolution() {
    let text = "load(\":a.bzl\", \"x\", y = \"z\")\ndef f(p, *a, **k):\n    for i in p:\n        q = i\n    return [j for j in q]\n";
    let p = parse(text);
    let a = analyze(&p, FileKind::Extension);
    let kinds: Vec<(&str, BindKind)> = a.bindings.iter().map(|b| (b.name.as_str(), b.kind)).collect();
    assert!(kinds.contains(&("x", BindKind::Load { load_ix: 0, sym_ix: 0 })));
    assert!(kinds.contains(&("y", BindKind::Load { load_ix: 0, sym_ix: 1 })));
    assert!(kinds.iter().any(|(n, k)| *n == "i" && *k == BindKind::For));
    assert!(kinds.iter().any(|(n, k)| *n == "j" && *k == BindKind::Comp));
    // `q` (read in the comprehension) resolves to the assignment in the loop body.
    let q_read = text.rfind("in q").unwrap() as u32 + 3;
    let r = a.ref_at(q_read).unwrap();
    assert_eq!(a.binding(r.target.unwrap()).unwrap().kind, BindKind::Assign);
    assert_eq!(a.loads.len(), 1);
    assert_eq!(a.loads[0].symbols[1].local, "y");
    assert_eq!(a.loads[0].symbols[1].name, "z");
}

#[test]
fn list_item_removal_takes_one_separator() {
    use crate::diag::list_item_removal;
    let items = [TextRange::new(0, 1), TextRange::new(3, 4), TextRange::new(6, 7)];
    assert_eq!(list_item_removal(&items, 0), TextRange::new(0, 3));
    assert_eq!(list_item_removal(&items, 1), TextRange::new(3, 6));
    assert_eq!(list_item_removal(&items, 2), TextRange::new(4, 7));
    assert_eq!(list_item_removal(&items[..1], 0), TextRange::new(0, 1));
    assert_eq!(list_item_removal(&items, 9), TextRange::default());
}

#[test]
fn render_expr_is_compact_and_bounded() {
    let p = parse("x = f(a, b = [1, \"s\"], *c, **d) + -1\n");
    let Stmt::Assign(asg) = &p.file.stmts[0] else { panic!() };
    let v = asg.value.as_ref().unwrap();
    assert_eq!(crate::util::render_expr(v, 100), "f(a, b = [1, \"s\"], *c, **d) + -1");
    assert_eq!(crate::util::render_expr(v, 5), "f(a, …");
}
