//! C/C++ gutter scanner (§4.5.2): googletest `TEST`, `TEST_F`, `TEST_P`, `TYPED_TEST`, `TYPED_TEST_P`, fixture classes
//! deriving from `testing::Test` / `testing::TestWithParam<…>`, and `int main(`.

use super::lex::{Flavor, Tok, Token, tokenize};
use super::{Entry, EntryKind, GtestKind};

pub(crate) fn scan(text: &str) -> Vec<Entry> {
    let toks = tokenize(text, Flavor::Cpp);
    let ident = |i: usize| toks.get(i).and_then(Token::ident);
    let punct = |i: usize, c: char| toks.get(i).is_some_and(|t| t.is_punct(c));
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(t) = toks.get(i) {
        let Tok::Ident(id) = &t.tok else {
            i += 1;
            continue;
        };
        let kind = match id.as_str() {
            "TEST" => Some(GtestKind::Test),
            "TEST_F" => Some(GtestKind::TestF),
            "TEST_P" => Some(GtestKind::TestP),
            "TYPED_TEST" => Some(GtestKind::TypedTest),
            "TYPED_TEST_P" => Some(GtestKind::TypedTestP),
            _ => None,
        };
        if let Some(kind) = kind
            && punct(i + 1, '(')
            && let (Some(suite), true, Some(name), true) =
                (ident(i + 2), punct(i + 3, ','), ident(i + 4), punct(i + 5, ')'))
        {
            out.push(Entry {
                line: t.line,
                kind: EntryKind::Gtest { suite: suite.to_string(), name: Some(name.to_string()), kind },
            });
            i += 6;
            continue;
        }
        if (id == "class" || id == "struct")
            && let Some(name) = ident(i + 1)
            && punct(i + 2, ':')
            && let Some(kind) = fixture_base(&toks, i + 3)
        {
            out.push(Entry { line: t.line, kind: EntryKind::Gtest { suite: name.to_string(), name: None, kind } });
            i += 3;
            continue;
        }
        if id == "main" && punct(i + 1, '(') && i > 0 && ident(i - 1) == Some("int") {
            out.push(Entry { line: t.line, kind: EntryKind::Main });
        }
        i += 1;
    }
    // A fixture class takes the macro kind of its tests (typed fixtures derive from `testing::Test` too).
    let kinds: Vec<(String, GtestKind)> = out
        .iter()
        .filter_map(|e| match &e.kind {
            EntryKind::Gtest { suite, name: Some(_), kind } => Some((suite.clone(), *kind)),
            _ => None,
        })
        .collect();
    for e in &mut out {
        if let EntryKind::Gtest { suite, name: None, kind } = &mut e.kind
            && let Some((_, k)) = kinds.iter().find(|(s, _)| s == suite)
        {
            *kind = *k;
        }
    }
    out
}

/// `public ::testing::Test {` / `public testing::TestWithParam<int> {` from `i` (after the `:`).
fn fixture_base(toks: &[Token], mut i: usize) -> Option<GtestKind> {
    let ident = |k: usize| toks.get(k).and_then(Token::ident);
    let punct = |k: usize, c: char| toks.get(k).is_some_and(|t| t.is_punct(c));
    if matches!(ident(i), Some("public" | "protected" | "private" | "virtual")) {
        i += 1;
    }
    while punct(i, ':') {
        i += 1;
    }
    if ident(i) != Some("testing") {
        return None;
    }
    i += 1;
    if !(punct(i, ':') && punct(i + 1, ':')) {
        return None;
    }
    match ident(i + 2)? {
        "Test" => Some(GtestKind::TestF),
        "TestWithParam" => Some(GtestKind::TestP),
        _ => None,
    }
}
