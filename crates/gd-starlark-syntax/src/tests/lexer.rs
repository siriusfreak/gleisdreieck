//! Lexer tests: HG `StarlarkLexerTest` cases, literal tables, logical stream, string helpers.
use super::hg_lexer_cases::HG_LEXER_CASES;
use crate::lexer::{self, Kw, Op, Token, TokenKind as T, lex, logical, string_info, unescape};
use gd_core::TextRange;

fn kinds(text: &str) -> Vec<T> {
    lex(text).into_iter().map(|t| t.kind).collect()
}

fn texts(text: &str) -> Vec<(T, &str)> {
    lex(text).into_iter().map(|t| (t.kind, &text[t.range.as_usize()])).collect()
}

fn logical_names(text: &str) -> Vec<&'static str> {
    let toks = lex(text);
    let mut out: Vec<&'static str> = logical(text, &toks).into_iter().map(|t| t.kind.debug_name()).collect();
    assert_eq!(out.pop(), Some("end of file"));
    out
}

fn assert_tiles(text: &str, toks: &[Token]) {
    let mut pos = 0;
    for t in toks {
        assert_eq!(t.range.start, pos, "gap/overlap before {t:?} in {text:?}");
        assert!(t.range.end > t.range.start, "empty token {t:?}");
        assert!(text.is_char_boundary(t.range.start as usize) && text.is_char_boundary(t.range.end as usize));
        pos = t.range.end;
    }
    assert_eq!(pos as usize, text.len());
}

#[test]
fn hg_indenting_lexer_cases() {
    let mut failures = Vec::new();
    for (name, code, expected) in HG_LEXER_CASES {
        let got = logical_names(code);
        if got != *expected {
            failures.push(format!("{name}: {code:?}\n  ours {got:?}\n  HG   {expected:?}"));
        }
        assert_tiles(code, &lex(code));
    }
    assert!(HG_LEXER_CASES.len() >= 60);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn numbers() {
    let cases: &[(&str, &[(T, &str)])] = &[
        ("0", &[(T::Int, "0")]),
        ("42", &[(T::Int, "42")]),
        ("0x1F", &[(T::Int, "0x1F")]),
        ("0XaB", &[(T::Int, "0XaB")]),
        ("0o17", &[(T::Int, "0o17")]),
        ("0O7", &[(T::Int, "0O7")]),
        ("007", &[(T::Int, "0"), (T::Int, "0"), (T::Int, "7")]),
        ("0x", &[(T::Int, "0"), (T::Ident, "x")]),
        ("0o8", &[(T::Int, "0"), (T::Ident, "o8")]),
        ("1.", &[(T::Float, "1.")]),
        ("1.5", &[(T::Float, "1.5")]),
        ("00.5", &[(T::Float, "00.5")]),
        (".5", &[(T::Float, ".5")]),
        (".5e-3", &[(T::Float, ".5e-3")]),
        ("1e3", &[(T::Float, "1e3")]),
        ("1E+3", &[(T::Float, "1E+3")]),
        ("1.e5", &[(T::Float, "1.e5")]),
        ("1e", &[(T::Int, "1"), (T::Ident, "e")]),
        ("1_000", &[(T::Int, "1"), (T::Ident, "_000")]),
        ("1.foo", &[(T::Float, "1."), (T::Ident, "foo")]),
        ("x.y", &[(T::Ident, "x"), (T::Dot, "."), (T::Ident, "y")]),
    ];
    for (text, want) in cases {
        assert_eq!(texts(text), *want, "{text}");
    }
}

#[test]
fn strings_and_bytes() {
    let cases: &[(&str, &[(T, &str)])] = &[
        (r#""a""#, &[(T::String, r#""a""#)]),
        ("'a'", &[(T::String, "'a'")]),
        (r#"r"a\"b""#, &[(T::String, r#"r"a\"b""#)]),
        (r#"b"x""#, &[(T::Bytes, r#"b"x""#)]),
        (r#"br'x'"#, &[(T::Bytes, r#"br'x'"#)]),
        (r#"rb'x'"#, &[(T::Bytes, r#"rb'x'"#)]),
        (r#"R"x""#, &[(T::Ident, "R"), (T::String, r#""x""#)]),
        (r#"B"x""#, &[(T::Ident, "B"), (T::String, r#""x""#)]),
        (r#"rr"x""#, &[(T::Ident, "rr"), (T::String, r#""x""#)]),
        (r#"u"x""#, &[(T::Ident, "u"), (T::String, r#""x""#)]),
        ("\"\"\"a\nb\"\"\"", &[(T::String, "\"\"\"a\nb\"\"\"")]),
        ("'''a'b''c'''", &[(T::String, "'''a'b''c'''")]),
        ("\"\"", &[(T::String, "\"\"")]),
        ("\"\" \"\"", &[(T::String, "\"\""), (T::Whitespace, " "), (T::String, "\"\"")]),
        // Unterminated: up to the line end (single) or the text end (triple).
        ("\"abc\nx", &[(T::String, "\"abc"), (T::Newline, "\n"), (T::Ident, "x")]),
        ("'abc", &[(T::String, "'abc")]),
        ("\"\"\"abc\nx", &[(T::String, "\"\"\"abc\nx")]),
        // A backslash escapes the line break inside a single-quoted string.
        ("\"a\\\nb\"", &[(T::String, "\"a\\\nb\"")]),
        ("\"a\\\r\nb\"", &[(T::String, "\"a\\\r\nb\"")]),
        // A trailing backslash at the text end is not part of the string.
        ("\"a\\", &[(T::String, "\"a"), (T::BadChar, "\\")]),
        ("\"\"\"a\"", &[(T::String, "\"\"\"a"), (T::String, "\"")]),
        ("\"\"\"a\"\"\"\"", &[(T::String, "\"\"\"a\"\"\""), (T::String, "\"")]),
        ("\"é\"", &[(T::String, "\"é\"")]),
    ];
    for (text, want) in cases {
        assert_eq!(texts(text), *want, "{text:?}");
    }
}

#[test]
fn keywords_identifiers_operators() {
    assert_eq!(
        kinds("and or not in def lambda load None True False pass"),
        [
            T::Keyword(Kw::And),
            T::Whitespace,
            T::Keyword(Kw::Or),
            T::Whitespace,
            T::Keyword(Kw::Not),
            T::Whitespace,
            T::Keyword(Kw::In),
            T::Whitespace,
            T::Keyword(Kw::Def),
            T::Whitespace,
            T::Keyword(Kw::Lambda),
            T::Whitespace,
            T::Keyword(Kw::Load),
            T::Whitespace,
            T::Keyword(Kw::None),
            T::Whitespace,
            T::Keyword(Kw::True),
            T::Whitespace,
            T::Keyword(Kw::False),
            T::Whitespace,
            T::Keyword(Kw::Pass),
        ]
    );
    for w in [
        "as", "assert", "async", "await", "class", "del", "except", "finally", "from", "global", "import", "is",
        "nonlocal", "raise", "try", "while", "with", "yield",
    ] {
        let k = Kw::from_word(w).unwrap();
        assert!(k.is_reserved());
        assert_eq!(k.as_str(), w);
        assert_eq!(kinds(w), [T::ReservedKeyword(k)]);
    }
    assert_eq!(kinds("type"), [T::Ident]);
    assert_eq!(kinds("android"), [T::Ident]);
    assert_eq!(kinds("_x1"), [T::Ident]);
    assert_eq!(texts("größe"), [(T::Ident, "größe")]);
    assert_eq!(texts("名前"), [(T::Ident, "名前")]);
    assert_eq!(texts("€"), [(T::BadChar, "€")]);
    let ops = "+ - * ** / // % ~ & | ^ << >> = == != < > <= >= += -= *= /= //= %= &= |= ^= <<= >>=";
    let got: Vec<T> = lex(ops).into_iter().map(|t| t.kind).filter(|k| *k != T::Whitespace).collect();
    let want: Vec<T> = [
        Op::Plus,
        Op::Minus,
        Op::Star,
        Op::StarStar,
        Op::Slash,
        Op::SlashSlash,
        Op::Percent,
        Op::Tilde,
        Op::Amp,
        Op::Pipe,
        Op::Caret,
        Op::Shl,
        Op::Shr,
        Op::Assign,
        Op::EqEq,
        Op::NotEq,
        Op::Lt,
        Op::Gt,
        Op::Le,
        Op::Ge,
        Op::PlusEq,
        Op::MinusEq,
        Op::StarEq,
        Op::SlashEq,
        Op::SlashSlashEq,
        Op::PercentEq,
        Op::AmpEq,
        Op::PipeEq,
        Op::CaretEq,
        Op::ShlEq,
        Op::ShrEq,
    ]
    .into_iter()
    .map(T::Op)
    .collect();
    assert_eq!(got, want);
    for (t, (k, s)) in lex(ops).into_iter().filter(|t| t.kind != T::Whitespace).zip(want.iter().map(|k| (k, ops))) {
        if let T::Op(o) = k {
            assert_eq!(&s[t.range.as_usize()], o.as_str());
        }
    }
    assert_eq!(
        kinds("()[]{},;:.->...!$?@`"),
        [
            T::LParen,
            T::RParen,
            T::LBracket,
            T::RBracket,
            T::LBrace,
            T::RBrace,
            T::Comma,
            T::Semicolon,
            T::Colon,
            T::Dot,
            T::Arrow,
            T::Ellipsis,
            T::BadChar,
            T::BadChar,
            T::BadChar,
            T::BadChar,
            T::BadChar
        ]
    );
    assert_eq!(kinds(":="), [T::Colon, T::Op(Op::Assign)]);
    assert_eq!(kinds("...."), [T::Ellipsis, T::Dot]);
}

#[test]
fn trivia_tokens() {
    assert_eq!(
        texts("x  \t# c\n\\\n  y\r\nz\r"),
        [
            (T::Ident, "x"),
            (T::Whitespace, "  \t"),
            (T::Comment, "# c"),
            (T::Newline, "\n"),
            (T::LineContinuation, "\\\n"),
            (T::Whitespace, "  "),
            (T::Ident, "y"),
            (T::Newline, "\r\n"),
            (T::Ident, "z"),
            (T::Whitespace, "\r"),
        ]
    );
    assert_eq!(texts("\\\r\nx"), [(T::LineContinuation, "\\\r\n"), (T::Ident, "x")]);
    assert_eq!(texts("# a\r\n"), [(T::Comment, "# a"), (T::Newline, "\r\n")]);
    assert_eq!(texts("\x0c"), [(T::BadChar, "\x0c")]);
    assert!(lex("").is_empty());
}

#[test]
fn logical_indentation() {
    // Tabs advance to the next multiple of 8: `\tb` (8) and 8 spaces are the same level.
    assert_eq!(
        logical_names("if a:\n\tb\n        c\n"),
        [
            "if",
            "identifier",
            ":",
            "end of statement",
            "indent",
            "identifier",
            "end of statement",
            "identifier",
            "end of statement",
            "dedent"
        ]
    );
    // Two spaces then a tab = 8.
    assert_eq!(
        logical_names("if a:\n  \tb\n        c"),
        [
            "if",
            "identifier",
            ":",
            "end of statement",
            "indent",
            "identifier",
            "end of statement",
            "identifier",
            "end of statement",
            "dedent"
        ]
    );
    // CRLF behaves like LF.
    assert_eq!(logical_names("if a:\r\n    b\r\nc\r\n"), logical_names("if a:\n    b\nc\n"));
    // Inconsistent dedent.
    assert_eq!(
        logical_names("if a:\n    b\n  c\n"),
        [
            "if",
            "identifier",
            ":",
            "end of statement",
            "indent",
            "identifier",
            "end of statement",
            "inconsistent dedent",
            "dedent",
            "identifier",
            "end of statement"
        ]
    );
    // Line continuation joins lines; blank and comment lines do not count.
    assert_eq!(
        logical_names("x = 1 + \\\n    2\n\n# c\ny"),
        ["identifier", "=", "integer", "+", "integer", "end of statement", "identifier", "end of statement"]
    );
    assert!(logical_names("").is_empty());
    assert!(logical_names("# only\n\n").is_empty());
}

#[test]
fn logical_bracket_recovery() {
    // An unclosed bracket ends before a statement keyword, an operand at the opener's indent, or the text end.
    assert_eq!(
        logical_names("x = f(a\ny = 2"),
        [
            "identifier",
            "=",
            "identifier",
            "(",
            "identifier",
            "end of statement",
            "identifier",
            "=",
            "integer",
            "end of statement"
        ]
    );
    assert_eq!(
        logical_names("f(a,\nreturn"),
        ["identifier", "(", "identifier", ",", "end of statement", "return", "end of statement"]
    );
    // A deeper operand inside an unclosed bracket continues it, unless the line is a compound header.
    assert_eq!(
        logical_names("x = f(a\n    y)"),
        ["identifier", "=", "identifier", "(", "identifier", "identifier", ")", "end of statement"]
    );
    // Strings after strings stay inside (implicit concatenation style).
    assert_eq!(
        logical_names("x = (\n\"a\"\n\"b\"\n)"),
        ["identifier", "=", "(", "string", "string", ")", "end of statement"]
    );
}

#[test]
fn logical_offsets_and_line_flags() {
    let text = "if a:\n    b\nc";
    let toks = lex(text);
    let ls = lexer::logical_stream(text, &toks);
    let find = |k: T| ls.tokens.iter().position(|t| t.kind == k).unwrap();
    assert_eq!(ls.tokens[find(T::StatementBreak)].range, TextRange::empty(5));
    assert_eq!(ls.tokens[find(T::Indent)].range, TextRange::empty(10));
    assert_eq!(ls.tokens[find(T::Dedent)].range, TextRange::empty(12));
    assert_eq!(ls.tokens.last().unwrap().kind, T::Eof);
    assert_eq!(ls.tokens.len(), ls.nl_before.len());
    let b = ls.tokens.iter().position(|t| t.kind == T::Ident && t.range.start == 10).unwrap();
    assert!(ls.nl_before[b]);
    assert!(ls.nl_before[0], "the first token follows a line break");
    assert!(!ls.nl_before[1]);
}

#[test]
fn string_info_and_unescape() {
    let info = |text: &str| string_info(text, &lex(text)[0]).unwrap();
    let i = info(r#""a\tb""#);
    assert_eq!((i.raw, i.bytes, i.triple, i.quote, i.terminated), (false, false, false, '"', true));
    assert_eq!(i.content, TextRange::new(1, 5));
    assert_eq!(unescape(r#""a\tb""#, &i), "a\tb");
    let i = info(r#"r'a\tb'"#);
    assert!(i.raw && !i.bytes && i.quote == '\'');
    assert_eq!(unescape(r#"r'a\tb'"#, &i), "a\\tb");
    let i = info(r#"rb"x""#);
    assert!(i.raw && i.bytes);
    assert_eq!(i.content, TextRange::new(3, 4));
    let i = info("'''abc");
    assert!(i.triple && !i.terminated);
    assert_eq!(i.content, TextRange::new(3, 6));
    let i = info("\"abc");
    assert!(!i.terminated);
    assert_eq!(i.content, TextRange::new(1, 4));
    let i = info("\"\"");
    assert!(i.terminated && !i.triple && i.content.is_empty());
    assert!(string_info("x", &lex("x")[0]).is_none());
    let cases = [
        (r#""\\ \' \" \n \r \t \a \b \f \v""#, "\\ ' \" \n \r \t \u{7} \u{8} \u{c} \u{b}"),
        (r#""\101\x41\u0041\U00000041""#, "AAAA"),
        (r#""\0\7""#, "\u{0}\u{7}"),
        (r#""\q\x4""#, "\\q\\x4"),
        ("\"a\\\nb\"", "ab"),
        (r#""\u00e9""#, "é"),
        (r#""\U0011FFFF""#, "\\U0011FFFF"),
        (r#""\""#, "\""), // unterminated: the backslash escapes the quote
    ];
    for (text, want) in cases {
        let toks = lex(text);
        let i = string_info(text, &toks[0]).unwrap();
        assert_eq!(unescape(text, &i), want, "{text}");
    }
}

#[test]
fn lexer_is_lossless_on_mutations() {
    let base = "load(\":a.bzl\", \"x\")\ndef f(a, *b, **c):\n    \"\"\"doc\"\"\"\n    return [x for x in a if x] # c\n";
    for text in gd_core::testutil::mutate(base, 7, 2000) {
        let toks = lex(&text);
        assert_tiles(&text, &toks);
        let l = logical(&text, &toks);
        assert_eq!(l.last().map(|t| t.kind), Some(T::Eof));
    }
}
