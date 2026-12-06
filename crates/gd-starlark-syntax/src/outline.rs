//! Structure view (HG `structureView/StarlarkStructureViewFactory.kt`): in file order, top-level `def`s, type aliases,
//! names bound by top-level assignments and declarations (destructured, `_` excluded) and, in BUILD files, rule
//! targets (name = the `name` value, detail = the rule kind). Leaves only.
use super::{FileKind, Parse};
use crate::ast::{Expr, ParamKind, Stmt};
use crate::query;
use gd_core::TextRange;

/// One structure-view entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    /// Displayed name.
    pub name: String,
    /// Gray detail text (rule kind for targets, parameter list for functions).
    pub detail: Option<String>,
    /// SDK symbol kind.
    pub kind: &'static str,
    /// The whole declaration.
    pub range: TextRange,
    /// Where navigation lands.
    pub name_range: TextRange,
    /// Index of the parent item in the returned list.
    pub parent: Option<usize>,
}

/// SDK symbol kind of a BUILD rule target.
pub const TARGET_SYMBOL_KIND: &str = "struct";

/// Names bound by an assignment target (HG `boundNames`): names, through parentheses, tuples, lists and `*`.
pub fn bound_names(target: &Expr) -> Vec<&crate::ast::Ident> {
    let mut out = Vec::new();
    let mut stack = vec![target];
    while let Some(e) = stack.pop() {
        match e {
            Expr::Ident(i) if i.name != "_" && !i.name.is_empty() => out.push(i),
            Expr::Paren(inner, _) => stack.push(inner),
            Expr::Tuple(t) => stack.extend(t.elems.iter().rev()),
            Expr::List(l) => stack.extend(l.elems.iter().rev()),
            Expr::Star(s) => stack.extend(s.expr.as_deref()),
            _ => {}
        }
    }
    out
}

fn param_detail(params: &[crate::ast::Param]) -> String {
    let parts: Vec<String> = params
        .iter()
        .map(|p| {
            let name = p.name.as_ref().map_or("", |n| n.name.as_str());
            match p.kind {
                ParamKind::Mandatory => name.to_string(),
                ParamKind::Optional => format!("{name} = …"),
                ParamKind::Varargs => format!("*{name}"),
                ParamKind::KwOnlyMarker => "*".to_string(),
                ParamKind::Kwargs => format!("**{name}"),
            }
        })
        .collect();
    format!("({})", parts.join(", "))
}

/// HG StructureView: defs, type aliases, top-level assigned names, rule targets (detail = rule kind).
pub fn outline(p: &Parse, kind: FileKind, text: &str) -> Vec<OutlineItem> {
    let _ = text;
    let mut out = Vec::new();
    let item = |name: &str, detail: Option<String>, kind: &'static str, range: TextRange, name_range: TextRange| {
        OutlineItem { name: name.to_string(), detail, kind, range, name_range, parent: None }
    };
    for s in &p.file.stmts {
        match s {
            Stmt::Def(d) if !d.name.name.is_empty() => {
                out.push(item(&d.name.name, Some(param_detail(&d.params)), "function", d.range, d.name.range));
            }
            Stmt::TypeAlias(t) if !t.name.name.is_empty() => {
                out.push(item(&t.name.name, None, "type-alias", t.range, t.name.range));
            }
            Stmt::Assign(a) => {
                for t in &a.targets {
                    for n in bound_names(t) {
                        out.push(item(&n.name, None, "variable", a.range, n.range));
                    }
                }
            }
            Stmt::TypeDecl(t) if t.name.name != "_" => {
                out.push(item(&t.name.name, None, "variable", t.range, t.name.range));
            }
            Stmt::Expr(es) if kind == FileKind::Build => {
                if let Expr::Call(call) = &es.expr
                    && let Some(name) = query::named_arg(call, "name").and_then(Expr::as_str)
                {
                    let detail = call.callee.dotted_name();
                    out.push(item(&name.value, detail, TARGET_SYMBOL_KIND, call.range, name.range));
                }
            }
            _ => {}
        }
    }
    out
}
