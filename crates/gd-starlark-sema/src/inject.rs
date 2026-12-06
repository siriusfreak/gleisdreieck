//! Shell injection into `genrule(cmd = …, cmd_bash = …)` (port of HG `GenruleCommandShellInjector`).
//!
//! The argument value may be a string literal, a `+` concatenation, a `"sep".join([...])` call on a list literal or
//! parentheses around any of these, nested arbitrarily; the contents of every literal reachable this way are
//! returned in source order (the plugin injects language `shellscript` into them).

use crate::util;
use gd_core::TextRange;
use gd_starlark_syntax::Parse;
use gd_starlark_syntax::ast::{Arg, BinOp, Expr};

const SHELL_COMMAND_ARGUMENTS: [&str; 2] = ["cmd", "cmd_bash"];
const GENRULE_FUNCTIONS: [&str; 2] = ["genrule", "native.genrule"];

pub(crate) fn injections(p: &Parse) -> Vec<TextRange> {
    let mut out = Vec::new();
    for call in util::all_calls(&p.file) {
        let Some(name) = util::callee_name(call) else { continue };
        if !GENRULE_FUNCTIONS.contains(&name.as_str()) {
            continue;
        }
        for a in &call.args {
            if let Arg::Named { name, value, .. } = a
                && SHELL_COMMAND_ARGUMENTS.contains(&name.name.as_str())
            {
                collect(value, &mut out);
            }
        }
    }
    out.sort_by_key(|r| r.start);
    out
}

/// Literal parts in source order (explicit work list: `+` chains may be ~1000 deep).
fn collect(e: &Expr, out: &mut Vec<TextRange>) {
    let mut work: Vec<&Expr> = vec![e];
    while let Some(e) = work.pop() {
        match e {
            Expr::Str(s) => out.push(s.content_range),
            Expr::Binary(b) if b.op == BinOp::Add => {
                if let Some(r) = &b.rhs {
                    work.push(r);
                }
                work.push(&b.lhs);
            }
            Expr::Paren(inner, _) if !matches!(inner.as_ref(), Expr::Tuple(_)) => work.push(inner),
            Expr::Call(c) => {
                let Expr::Dot(d) = c.callee.as_ref() else { continue };
                if !matches!(d.object.as_ref(), Expr::Str(_)) || d.name.as_ref().is_none_or(|n| n.name != "join") {
                    continue;
                }
                if let [Arg::Positional(Expr::List(l))] = c.args.as_slice() {
                    work.extend(l.elems.iter().rev());
                }
            }
            _ => {}
        }
    }
}
