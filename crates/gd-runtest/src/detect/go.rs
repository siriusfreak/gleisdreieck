//! Go gutter scanner (§4.5.2): `func TestX(t *testing.T)`, `t.Run("sub", func(t *testing.T) {…})` chains with literal
//! names (HG `BazelGoRunConfigurationProducer` via GoLand's `findSubTestInContext`), and `func main` in package main.

use super::lex::{Flavor, Tok, Token, tokenize};
use super::{Entry, EntryKind};

/// GoLand `GoTestFinder.isTestFunctionName` for the `Test` prefix: `Test` alone or followed by a non-lowercase rune.
pub(crate) fn is_test_func_name(name: &str) -> bool {
    match name.strip_prefix("Test") {
        Some(rest) => rest.chars().next().is_none_or(|c| !c.is_lowercase()),
        None => false,
    }
}

pub(crate) fn scan(text: &str) -> Vec<Entry> {
    let toks = tokenize(text, Flavor::Go);
    let ident = |i: usize| toks.get(i).and_then(Token::ident);
    let punct = |i: usize, c: char| toks.get(i).is_some_and(|t| t.is_punct(c));
    let mut out = Vec::new();
    let mut is_main_pkg = false;
    let mut depth = 0usize;
    // (name, body depth): the test function and its subtests.
    let mut frames: Vec<(String, usize)> = Vec::new();
    // A test function or subtest whose body `{` comes next.
    let mut pending: Option<String> = None;
    let mut i = 0usize;
    while let Some(t) = toks.get(i) {
        match &t.tok {
            Tok::Ident(id) if id == "package" && depth == 0 => {
                is_main_pkg = ident(i + 1) == Some("main");
            }
            Tok::Ident(id) if id == "func" && depth == 0 => {
                // Methods (`func (r T) Name`) are not tests.
                if let Some(name) = ident(i + 1)
                    && punct(i + 2, '(')
                {
                    let line = toks.get(i + 1).map_or(t.line, |n| n.line);
                    if name == "main" && is_main_pkg && punct(i + 3, ')') {
                        out.push(Entry { line, kind: EntryKind::Main });
                    } else if is_test_func_name(name) && takes_testing_t(&toks, i + 3) {
                        out.push(Entry { line, kind: EntryKind::GoTest { name: name.to_string() } });
                        pending = Some(name.to_string());
                    }
                    i += 2;
                    continue;
                }
            }
            Tok::Ident(id) if id == "Run" && !frames.is_empty() && i > 0 && punct(i - 1, '.') && punct(i + 1, '(') => {
                if let Some(Tok::Str(name)) = toks.get(i + 2).map(|t| &t.tok)
                    && punct(i + 3, ',')
                    && ident(i + 4) == Some("func")
                {
                    let mut path: Vec<String> = frames.iter().map(|(n, _)| n.clone()).collect();
                    path.push(name.clone());
                    out.push(Entry { line: t.line, kind: EntryKind::GoSubtest { path } });
                    pending = Some(name.clone());
                    i += 5;
                    continue;
                }
            }
            Tok::Punct('{') => {
                depth += 1;
                if let Some(name) = pending.take() {
                    frames.push((name, depth));
                }
            }
            Tok::Punct('}') => {
                depth = depth.saturating_sub(1);
                while frames.last().is_some_and(|(_, d)| *d > depth) {
                    frames.pop();
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// `t *testing.T)` starting at `i` (the parameter name).
fn takes_testing_t(toks: &[Token], i: usize) -> bool {
    let ident = |k: usize| toks.get(k).and_then(Token::ident);
    let punct = |k: usize, c: char| toks.get(k).is_some_and(|t| t.is_punct(c));
    ident(i).is_some()
        && punct(i + 1, '*')
        && ident(i + 2) == Some("testing")
        && punct(i + 3, '.')
        && ident(i + 4) == Some("T")
        && punct(i + 5, ')')
}
