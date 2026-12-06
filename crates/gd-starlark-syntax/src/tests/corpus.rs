//! Acceptance (1)–(3): the HG parser corpus (`third_party/hirschgarten/starlark-syntax/testdata/parser`).
use crate::ast::Stmt;
use crate::parse;
use std::path::{Path, PathBuf};

pub(super) fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/hirschgarten/starlark-syntax/testdata")
}

/// `(name, input text, golden text)` of one corpus directory. Inputs are trimmed like IntelliJ's `ParsingTestCase`.
pub(super) fn cases(dir: &str) -> Vec<(String, String, String)> {
    let dir = testdata().join("parser").join(dir);
    let mut out = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.extension().is_some_and(|e| e == "bzl") {
            let text = std::fs::read_to_string(&p).unwrap().trim().to_string();
            let golden = std::fs::read_to_string(p.with_extension("txt")).unwrap();
            out.push((p.file_stem().unwrap().to_string_lossy().into_owned(), text, golden));
        }
    }
    assert!(!out.is_empty(), "no cases in {}", dir.display());
    out
}

/// Depth-1 `Starlark…(` nodes of a PSI dump (the acceptance criterion's count).
pub(super) fn golden_top_level(golden: &str) -> usize {
    golden
        .lines()
        .filter(|l| {
            l.strip_prefix("  Starlark").is_some_and(|rest| {
                let word: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                !word.is_empty() && rest[word.len()..].starts_with('(')
            })
        })
        .count()
}

fn top_level(stmts: &[Stmt]) -> usize {
    stmts.iter().filter(|s| !matches!(s, Stmt::Error(_))).count()
}

const VALID_DIRS: &[&str] = &["complex", "expression", "function", "statement", "types"];

#[test]
fn corpus_valid_inputs_match_hg() {
    let mut failures = Vec::new();
    let mut n = 0;
    for dir in VALID_DIRS {
        for (name, text, golden) in cases(dir) {
            n += 1;
            let p = parse(&text);
            let golden_has_error = golden.contains("PsiErrorElement");
            if !golden_has_error && !p.errors.is_empty() {
                failures.push(format!("{dir}/{name}: unexpected errors {:?}", p.errors));
            }
            if golden_has_error && p.errors.is_empty() {
                failures.push(format!("{dir}/{name}: HG reports an error, we do not"));
            }
            let want = golden_top_level(&golden);
            let got = top_level(&p.file.stmts);
            if want != got {
                failures.push(format!("{dir}/{name}: {got} top-level statements, HG {want}"));
            }
        }
    }
    assert!(n >= 40, "only {n} cases");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn corpus_recovery_inputs_report_errors_and_keep_statements() {
    let mut failures = Vec::new();
    for (name, text, golden) in cases("recovery") {
        let p = parse(&text);
        // Two inputs have no error in HG either: `load("a.bzl")` (an inspection reports it) and `    x = 1`, whose
        // indent the trimmed fixture loses (checked untrimmed below).
        if p.errors.is_empty() && golden.contains("PsiErrorElement") {
            failures.push(format!("recovery/{name}: no error reported"));
        }
        if !p.errors.is_empty() && !golden.contains("PsiErrorElement") {
            failures.push(format!("recovery/{name}: unexpected errors {:?}", p.errors));
        }
        let want = golden_top_level(&golden);
        let got = top_level(&p.file.stmts);
        if want != got {
            failures.push(format!("recovery/{name}: {got} top-level statements, HG {want}"));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
    let untrimmed = std::fs::read_to_string(testdata().join("parser/recovery/UnexpectedIndent.bzl")).unwrap();
    let p = parse(&untrimmed);
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].message, "Unexpected indent");
    assert_eq!(top_level(&p.file.stmts), 1);
}

/// Acceptance (2), literal form: the statements after the first error are still present (their kinds, in order, are
/// a suffix of the kinds HG produces).
#[test]
fn corpus_recovery_later_statements_present() {
    fn kind(s: &Stmt) -> &'static str {
        match s {
            Stmt::Expr(_) => "ExpressionStatement",
            // HG makes `f(x): T` a declaration; our TypeDeclStmt needs a name, so it is an Assign without value.
            Stmt::Assign(a) if a.value.is_none() && a.ty.is_some() => "TypeDeclarationStatement",
            Stmt::Assign(_) => "AssignmentStatement",
            Stmt::AugAssign(_) => "AugAssignmentStatement",
            Stmt::TypeDecl(_) => "TypeDeclarationStatement",
            Stmt::Load(_) => "LoadStatement",
            Stmt::Def(_) => "FunctionDeclaration",
            Stmt::If(_) => "IfStatement",
            Stmt::For(_) => "ForStatement",
            Stmt::Return(_) => "ReturnStatement",
            Stmt::Pass(_) => "PassStatement",
            Stmt::Break(_) => "BreakStatement",
            Stmt::Continue(_) => "ContinueStatement",
            Stmt::TypeAlias(_) => "TypeAliasStatement",
            Stmt::Error(_) => "Error",
        }
    }
    let mut failures = Vec::new();
    for (name, text, golden) in cases("recovery") {
        let p = parse(&text);
        let hg: Vec<String> = golden
            .lines()
            .filter_map(|l| l.strip_prefix("  Starlark"))
            .filter_map(|rest| rest.split('(').next().map(str::to_string))
            .collect();
        let ours: Vec<&str> = p.file.stmts.iter().map(kind).filter(|k| *k != "Error").collect();
        if hg != ours {
            failures.push(format!("recovery/{name}: ours {ours:?}, HG {hg:?}"));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Pre-order node kinds of a HG PSI dump, without wrapper nodes and without the insides of load values.
fn hg_shape(golden: &str) -> Vec<String> {
    const WRAPPERS: &[&str] = &[
        "ArgumentExpression",
        "ArgumentList",
        "StatementList",
        "ParameterList",
        "TypeAnnotation",
        "KeyValueExpression",
        "TypeParameterList",
        "TypeParameter",
    ];
    const SKIP_SUBTREE: &[&str] = &["FilenameLoadValue", "StringLoadValue", "NamedLoadValue"];
    let mut out = Vec::new();
    let mut skip_below: Option<usize> = None;
    for line in golden.lines() {
        let indent = line.len() - line.trim_start().len();
        if let Some(d) = skip_below {
            if indent > d {
                continue;
            }
            skip_below = None;
        }
        let Some(rest) = line.trim_start().strip_prefix("Starlark") else { continue };
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric()).collect();
        if SKIP_SUBTREE.contains(&name.as_str()) {
            skip_below = Some(indent);
            continue;
        }
        if WRAPPERS.contains(&name.as_str()) {
            continue;
        }
        let name = match name.as_str() {
            "MandatoryParameter"
            | "OptionalParameter"
            | "VariadicParameter"
            | "KeywordVariadicParameter"
            | "KeywordOnlyBoundary" => "Parameter".to_string(),
            _ => name,
        };
        out.push(name);
    }
    out
}

/// The same shape from our tree.
fn our_shape(f: &crate::ast::File) -> Vec<String> {
    use crate::ast::*;
    fn e(x: &Expr, out: &mut Vec<String>) {
        let mut push = |s: &str| out.push(s.to_string());
        match x {
            Expr::Ident(_) => push("ReferenceExpression"),
            Expr::Dot(d) => {
                push("ReferenceExpression");
                e(&d.object, out);
            }
            Expr::Int(_) => push("IntegerLiteralExpression"),
            Expr::Float(_) => push("FloatLiteralExpression"),
            Expr::Str(_) | Expr::Bytes(_) => push("StringLiteralExpression"),
            Expr::Bool(l) if l.text == "True" => push("TrueLiteralExpression"),
            Expr::Bool(_) => push("FalseLiteralExpression"),
            Expr::None_(_) => push("NoneLiteralExpression"),
            Expr::Ellipsis(_) => push("EllipsisExpression"),
            Expr::List(l) => {
                push("ListLiteralExpression");
                l.elems.iter().for_each(|x| e(x, out));
            }
            Expr::Tuple(t) => {
                push("TupleExpression");
                t.elems.iter().for_each(|x| e(x, out));
            }
            Expr::Dict(d) => {
                push("DictLiteralExpression");
                for en in &d.entries {
                    if en.double_star {
                        out.push("DoubleStarExpression".into());
                    }
                    e(&en.key, out);
                    if let Some(v) = &en.value {
                        e(v, out);
                    }
                }
            }
            Expr::Paren(inner, _) => {
                push("ParenthesizedExpression");
                e(inner, out);
            }
            Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => {
                push(match x {
                    Expr::ListComp(_) => "ListCompExpression",
                    Expr::DictComp(_) => "DictCompExpression",
                    _ => "GeneratorExpression",
                });
                c.element.iter().for_each(|x| e(x, out));
                c.value.iter().for_each(|x| e(x, out));
                for cl in &c.clauses {
                    match cl {
                        CompClause::For { target, iter, .. } => {
                            target.iter().for_each(|x| e(x, out));
                            iter.iter().for_each(|x| e(x, out));
                        }
                        CompClause::If { cond, .. } => cond.iter().for_each(|x| e(x, out)),
                    }
                }
            }
            Expr::Call(c) => {
                push("CallExpression");
                e(&c.callee, out);
                for a in &c.args {
                    match a {
                        Arg::Positional(v) => e(v, out),
                        Arg::Named { value, .. } => {
                            out.push("NamedArgumentExpression".into());
                            e(value, out);
                        }
                        Arg::Star(v, _) | Arg::StarStar(v, _) => {
                            out.push("StarArgumentExpression".into());
                            e(v, out);
                        }
                    }
                }
            }
            Expr::Index(i) => {
                push("SubscriptionExpression");
                e(&i.object, out);
                i.index.iter().for_each(|x| e(x, out));
            }
            Expr::Slice(s) => {
                push("SliceExpression");
                e(&s.object, out);
                for x in [&s.start, &s.stop, &s.step].into_iter().flatten() {
                    e(x, out);
                }
            }
            Expr::Unary(u) => {
                push("PrefixExpression");
                u.operand.iter().for_each(|x| e(x, out));
            }
            Expr::Binary(b) => {
                push("BinaryExpression");
                e(&b.lhs, out);
                b.rhs.iter().for_each(|x| e(x, out));
            }
            Expr::Cond(c) => {
                push("ConditionalExpression");
                e(&c.then, out);
                c.cond.iter().for_each(|x| e(x, out));
                c.else_.iter().for_each(|x| e(x, out));
            }
            Expr::Lambda(l) => {
                push("LambdaExpression");
                params(&l.params, out);
                l.body.iter().for_each(|x| e(x, out));
            }
            Expr::Star(s) => {
                push("StarExpression");
                s.expr.iter().for_each(|x| e(x, out));
            }
            Expr::Error(_) => push("Error"),
        }
    }
    fn params(ps: &[Param], out: &mut Vec<String>) {
        for p in ps {
            out.push("Parameter".into());
            p.ty.iter().for_each(|x| e(x, out));
            p.default.iter().for_each(|x| e(x, out));
        }
    }
    fn s(x: &Stmt, out: &mut Vec<String>) {
        let mut push = |s: &str| out.push(s.to_string());
        match x {
            Stmt::Expr(es) => {
                push("ExpressionStatement");
                e(&es.expr, out);
            }
            Stmt::Assign(a) => {
                push(if a.value.is_none() && a.ty.is_some() {
                    "TypeDeclarationStatement"
                } else {
                    "AssignmentStatement"
                });
                a.targets.iter().for_each(|x| e(x, out));
                a.ty.iter().for_each(|x| e(x, out));
                a.value.iter().for_each(|x| e(x, out));
            }
            Stmt::AugAssign(a) => {
                push("AugAssignmentStatement");
                e(&a.target, out);
                a.ty.iter().for_each(|x| e(x, out));
                a.value.iter().for_each(|x| e(x, out));
            }
            Stmt::TypeDecl(t) => {
                push("TypeDeclarationStatement");
                push("ReferenceExpression");
                e(&t.ty, out);
            }
            Stmt::Load(_) => push("LoadStatement"),
            Stmt::Def(d) => {
                push("FunctionDeclaration");
                params(&d.params, out);
                d.ret.iter().for_each(|x| e(x, out));
                d.body.iter().for_each(|x| s(x, out));
            }
            Stmt::If(i) => {
                push("IfStatement");
                i.cond.iter().for_each(|x| e(x, out));
                i.then.iter().for_each(|x| s(x, out));
                for (c, b) in &i.elifs {
                    c.iter().for_each(|x| e(x, out));
                    b.iter().for_each(|x| s(x, out));
                }
                i.else_.iter().flatten().for_each(|x| s(x, out));
            }
            Stmt::For(f) => {
                push("ForStatement");
                f.target.iter().for_each(|x| e(x, out));
                f.iter.iter().for_each(|x| e(x, out));
                f.body.iter().for_each(|x| s(x, out));
            }
            Stmt::Return(r) => {
                push("ReturnStatement");
                r.value.iter().for_each(|x| e(x, out));
            }
            Stmt::Pass(_) => push("PassStatement"),
            Stmt::Break(_) => push("BreakStatement"),
            Stmt::Continue(_) => push("ContinueStatement"),
            Stmt::TypeAlias(t) => {
                push("TypeAliasStatement");
                t.value.iter().for_each(|x| e(x, out));
            }
            Stmt::Error(_) => {}
        }
    }
    let mut out = Vec::new();
    f.stmts.iter().for_each(|x| s(x, &mut out));
    out
}

/// Stronger than acceptance (1): for every error-free HG golden the whole tree has the same shape (pre-order node
/// kinds, wrapper nodes ignored).
#[test]
fn corpus_valid_inputs_same_tree_shape() {
    let mut failures = Vec::new();
    for dir in VALID_DIRS {
        for (name, text, golden) in cases(dir) {
            if golden.contains("PsiErrorElement") {
                continue;
            }
            let p = parse(&text);
            let (hg, ours) = (hg_shape(&golden), our_shape(&p.file));
            if hg != ours {
                let at = hg.iter().zip(&ours).position(|(a, b)| a != b).unwrap_or(hg.len().min(ours.len()));
                failures.push(format!(
                    "{dir}/{name}: first difference at node {at}: ours {:?}, HG {:?}",
                    ours.get(at.saturating_sub(2)..(at + 3).min(ours.len())),
                    hg.get(at.saturating_sub(2)..(at + 3).min(hg.len()))
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Recovery inputs: the trees agree with HG's error-recovered PSI too (error nodes ignored).
#[test]
fn corpus_recovery_tree_shapes_agree() {
    let mut same = 0;
    let mut differ = Vec::new();
    for (name, text, golden) in cases("recovery") {
        let p = parse(&text);
        let ours: Vec<String> = our_shape(&p.file).into_iter().filter(|k| k != "Error").collect();
        if hg_shape(&golden) == ours {
            same += 1;
        } else {
            differ.push(name);
        }
    }
    assert!(differ.is_empty(), "{same} identical; differing: {differ:?}");
}
