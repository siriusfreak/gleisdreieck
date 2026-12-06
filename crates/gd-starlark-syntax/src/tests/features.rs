//! Highlights, outline, folding, query helpers and selection ranges.
use super::corpus::testdata;
use crate::folding::{Fold, FoldKind, folds};
use crate::highlight::{HlKind, highlights};
use crate::outline::outline;
use crate::query::{self, NodeRef};
use crate::{FileKind, parse, selection_ranges};
use gd_core::{LineIndex, TextRange};

/// The syntax-provider highlight kinds (`vendor/openidea-plugin/src/syntax.rs`, `Highlight::name`).
const SDK_HIGHLIGHT_KINDS: &[&str] = &[
    "keyword",
    "string",
    "string-special",
    "escape",
    "regexp",
    "atom",
    "number",
    "constant",
    "comment",
    "doc-comment",
    "function",
    "function-call",
    "builtin",
    "type",
    "namespace",
    "variable",
    "self-variable",
    "property",
    "attribute",
    "macro",
    "label",
    "tag",
    "operator",
    "punctuation",
];

/// The syntax-provider symbol kinds (`SymbolKind::name`).
const SDK_SYMBOL_KINDS: &[&str] = &[
    "module",
    "namespace",
    "package",
    "class",
    "interface",
    "struct",
    "enum",
    "enum-member",
    "trait",
    "function",
    "method",
    "constructor",
    "field",
    "property",
    "variable",
    "constant",
    "type-parameter",
    "type-alias",
    "macro",
    "event",
    "operator",
    "key",
];

fn hl_of(text: &str) -> Vec<(&str, &'static str)> {
    highlights(text).into_iter().map(|h| (&text[h.range.as_usize()], h.kind.as_sdk_str())).collect()
}

#[test]
fn highlight_kinds_are_sdk_kinds() {
    for k in [
        HlKind::Keyword,
        HlKind::String,
        HlKind::StringSpecial,
        HlKind::Escape,
        HlKind::Number,
        HlKind::Constant,
        HlKind::Comment,
        HlKind::DocComment,
        HlKind::Function,
        HlKind::FunctionCall,
        HlKind::Builtin,
        HlKind::Variable,
        HlKind::Property,
        HlKind::Attribute,
        HlKind::Operator,
        HlKind::Punctuation,
    ] {
        assert!(SDK_HIGHLIGHT_KINDS.contains(&k.as_sdk_str()), "{k:?}");
    }
}

#[test]
fn highlight_tokens() {
    let text = "\"\"\"Module doc.\"\"\"\nload(\":a.bzl\", \"x\")\n\ndef f(a, b = None):\n    \"\"\"Doc.\"\"\"\n    return a.b + len(x) # c\n\ncc_library(name = \"a\\tb\", srcs = [r\"\\d\"], v = 0x1F)\ntype T = int\nclass\n";
    let got = hl_of(text);
    let has = |s: &str, k: &str| got.contains(&(s, k));
    assert!(has("\"\"\"Module doc.\"\"\"", "doc-comment"), "{got:?}");
    assert!(has("\"\"\"Doc.\"\"\"", "doc-comment"));
    assert!(has("load", "keyword"));
    assert!(has("\":a.bzl\"", "string"));
    assert!(has("def", "keyword"));
    assert!(has("f", "function"));
    assert!(has("None", "constant"));
    assert!(has("return", "keyword"));
    assert!(has("b", "attribute"), "default parameter name");
    assert!(has("len", "builtin"));
    assert!(has("cc_library", "function-call"));
    assert!(has("name", "attribute"));
    assert!(has("\"a", "string") && has("\\t", "escape") && has("b\"", "string"));
    assert!(has("r\"\\d\"", "string"), "raw strings have no escapes");
    assert!(has("0x1F", "number"));
    assert!(has("# c", "comment"));
    assert!(has("+", "operator") && has("=", "operator"));
    assert!(has("(", "punctuation") && has(",", "punctuation") && has(":", "punctuation"));
    assert!(has("type", "keyword"));
    assert!(!got.iter().any(|(s, _)| *s == "class"), "reserved words are not coloured (HG)");
    // `.b` after a name is a property; plain names have no token.
    let got = hl_of("x = a.b\n");
    assert_eq!(got, [("=", "operator"), (".", "punctuation"), ("b", "property")]);
    let got = hl_of("x.f()\n");
    assert!(got.contains(&("f", "function-call")));
    // A string that is followed by more code on its line is not a docstring.
    let got = hl_of("\"a\" + b\n");
    assert!(got.contains(&("\"a\"", "string")));
}

#[test]
fn highlights_tile_without_overlap_on_corpus() {
    for text in super::robust::corpus() {
        let hl = highlights(&text);
        for w in hl.windows(2) {
            assert!(w[0].range.end <= w[1].range.start, "overlap {w:?}");
        }
        for h in &hl {
            assert!(!h.range.is_empty());
            assert!(SDK_HIGHLIGHT_KINDS.contains(&h.kind.as_sdk_str()));
        }
    }
}

fn names(text: &str, kind: FileKind) -> Vec<String> {
    outline(&parse(text), kind, text).into_iter().map(|o| o.name).collect()
}

/// Port of HG `StarlarkStructureViewTest`.
#[test]
fn outline_hg_structure_view_cases() {
    let text = "load(\":other.bzl\", \"imported\")\nZEBRA = 1\ndef helper(arg):\n    local = arg\n    return local\nalpha = rule(implementation = helper)\nprint(alpha)\n";
    assert_eq!(names(text, FileKind::Extension), ["ZEBRA", "helper", "alpha"]);
    let text =
        "type Names = list[str]\ncount: int\ntotal: int = 0\ndef helper():\n    local: int = 1\n    return local\n";
    assert_eq!(names(text, FileKind::Extension), ["Names", "count", "total", "helper"]);
    assert_eq!(
        names("first, (second, third), fourth = (1, (2, 3), 4)\n[fifth, sixth] = [5, 6]\n", FileKind::Extension),
        ["first", "second", "third", "fourth", "fifth", "sixth"]
    );
    assert_eq!(names("first, [second, third] = (1, [2, 3])\n", FileKind::Extension), ["first", "second", "third"]);
    assert_eq!(names("VALUES = [0]\nVALUES[[index for index in [0]][0]] = 1\n", FileKind::Extension), ["VALUES"]);
    assert!(names("", FileKind::Extension).is_empty());
    assert_eq!(names("VALUES = [item for item in [1, 2]]\n_ = 1\na.b = 2\n", FileKind::Extension), ["VALUES"]);
}

#[test]
fn outline_items() {
    let text = "load(\":d.bzl\", \"m\")\nX = 1\ndef f(a, b = 1, *c, **d):\n    pass\ncc_library(\n    name = \"lib\",\n)\nnative.genrule(name = \"g\")\nm(name = NAME)\n";
    let items = outline(&parse(text), FileKind::Build, text);
    let got: Vec<(&str, Option<&str>, &str)> =
        items.iter().map(|o| (o.name.as_str(), o.detail.as_deref(), o.kind)).collect();
    assert_eq!(
        got,
        [
            ("X", None, "variable"),
            ("f", Some("(a, b = …, *c, **d)"), "function"),
            ("lib", Some("cc_library"), "struct"),
            ("g", Some("native.genrule"), "struct"),
        ]
    );
    for o in &items {
        assert!(SDK_SYMBOL_KINDS.contains(&o.kind));
        assert!(o.range.contains_range(o.name_range));
        assert!(o.parent.is_none());
    }
    assert_eq!(&text[items[2].name_range.as_usize()], "\"lib\"");
    // Targets only in BUILD files.
    assert_eq!(names(text, FileKind::Extension), ["X", "f"]);
}

/// `(text without markup, expected (start line, end line) of multi-line folds)` of a HG folding fixture.
fn strip_fold_markup(marked: &str) -> (String, Vec<(u32, u32)>) {
    let mut text = String::new();
    let mut stack = Vec::new();
    let mut folds = Vec::new();
    let mut rest = marked;
    while !rest.is_empty() {
        if rest.starts_with("<fold text='") {
            let end = rest.find("'>").unwrap();
            stack.push(text.len());
            rest = &rest[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</fold>") {
            let start = stack.pop().unwrap();
            let li = LineIndex::new(&text);
            let (s, e) = (li.line_of(start as u32), li.line_of(text.len() as u32));
            if e > s {
                folds.push((s, e));
            }
            rest = r;
        } else {
            let c = rest.chars().next().unwrap();
            text.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    (text, folds)
}

fn fold_pairs(text: &str) -> Vec<Fold> {
    folds(&parse(text), text, &LineIndex::new(text))
}

/// Acceptance (5): every fold of HG `testData/starlark/folding` is produced; additional folds are only the
/// documented OpenIDEA additions (dicts, statement blocks).
#[test]
fn folding_matches_hg_testdata() {
    let dir = testdata().join("folding");
    let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    assert!(entries.len() >= 18);
    for p in entries {
        let marked = std::fs::read_to_string(&p).unwrap();
        let (text, expected) = strip_fold_markup(&marked);
        let actual = fold_pairs(&text);
        let pairs: Vec<(u32, u32)> = actual.iter().map(|f| (f.start_line, f.end_line)).collect();
        for e in &expected {
            assert!(pairs.contains(e), "{}: missing fold {e:?}; got {actual:?}", p.display());
        }
        let lines: Vec<&str> = text.lines().collect();
        for f in &actual {
            if expected.contains(&(f.start_line, f.end_line)) {
                continue;
            }
            let line = lines[f.start_line as usize].trim();
            let extension =
                line.starts_with("def ") || line.starts_with("if ") || line.starts_with("for ") || line.ends_with('{');
            assert!(extension && f.kind == FoldKind::Region, "{}: unexpected fold {f:?} at {line:?}", p.display());
        }
    }
}

#[test]
fn folding_extensions() {
    let text = "load(\":a.bzl\", \"a\")\nload(\n    \":b.bzl\",\n    \"b\",\n)\n# one\n# two\n# three\nx = 1  # trailing\n# alone\nD = {\n    \"k\": 1,\n}\ndef f():\n    if x:\n        pass\n    else:\n        y = 2\n        z = 3\n";
    let got = fold_pairs(text);
    let has = |s: u32, e: u32, k: FoldKind| got.iter().any(|f| f.start_line == s && f.end_line == e && f.kind == k);
    assert!(has(0, 4, FoldKind::Imports), "{got:?}");
    assert!(has(5, 7, FoldKind::Comment));
    assert!(has(10, 12, FoldKind::Region));
    assert!(has(13, 18, FoldKind::Region), "def");
    assert!(has(14, 15, FoldKind::Region), "if clause");
    assert!(has(16, 18, FoldKind::Region), "else clause");
    assert!(!got.iter().any(|f| f.start_line == 9), "a single comment line does not fold");
    // Sorted by start line, outer first, unique.
    for w in got.windows(2) {
        assert!(
            (w[0].start_line, std::cmp::Reverse(w[0].end_line)) < (w[1].start_line, std::cmp::Reverse(w[1].end_line))
        );
    }
    assert_eq!(FoldKind::Imports.as_sdk_str(), "imports");
    assert_eq!(FoldKind::Comment.as_sdk_str(), "comment");
    assert_eq!(FoldKind::Region.as_sdk_str(), "region");
}

#[test]
fn folding_regions_respect_statement_lists() {
    // A region opened at top level cannot be closed inside a function body.
    let text = "#region Outer\ndef helper(arg):\n    value = arg\n    #endregion\n";
    assert!(!fold_pairs(text).iter().any(|f| f.start_line == 0));
    // Leading and trailing comments at the body indent belong to the body.
    let text = "def f():\n    # region R\n    x = 1\n    # endregion\ny = 2\n";
    assert!(fold_pairs(text).iter().any(|f| (f.start_line, f.end_line) == (1, 3)));
    // A trailing comment at a smaller indent belongs to the outer list.
    let text = "# region R\ndef f():\n    x = 1\n# endregion\n";
    assert!(fold_pairs(text).iter().any(|f| (f.start_line, f.end_line) == (0, 3)));
    let text = "# <editor-fold desc=\"X\">\nA = 1\n# </editor-fold>\n";
    assert!(fold_pairs(text).iter().any(|f| (f.start_line, f.end_line) == (0, 2)));
    let text = "# regional\nA = 1\n# endregional\n";
    assert!(!fold_pairs(text).iter().any(|f| f.start_line == 0 && f.end_line == 2 && f.kind == FoldKind::Region));
}

#[test]
fn query_helpers() {
    let text = "cc_library(name = \"a\", tags = [\"manual\"] + [\"x\", 1])\nx = f(name = \"no\")\nnative.sh_test(name = \"t\")\nrule(name = NAME)\n[g(name = \"c\") for c in y]\nfoo()\n";
    let p = parse(text);
    let calls = query::top_level_calls(&p.file);
    let got: Vec<(&str, Option<&str>)> =
        calls.iter().map(|c| (c.callee_name, c.name.map(|n| n.value.as_str()))).collect();
    assert_eq!(got, [("cc_library", Some("a")), ("rule", None), ("foo", None)]);
    let tags = query::named_arg(calls[0].call, "tags").unwrap();
    let values: Vec<&str> = query::string_list(tags).iter().map(|s| s.value.as_str()).collect();
    assert_eq!(values, ["manual", "x"]);
    assert!(query::named_arg(calls[0].call, "deps").is_none());
    assert!(query::string_list(&crate::ast::Expr::None_(TextRange::empty(0))).is_empty());
    let targets = query::build_targets(&p, text);
    let got: Vec<(&str, &str, Vec<String>, u32)> =
        targets.iter().map(|t| (t.kind.as_str(), t.name.as_str(), t.tags.clone(), t.line)).collect();
    assert_eq!(
        got,
        [("cc_library", "a", vec!["manual".to_string(), "x".to_string()], 0), ("native.sh_test", "t", vec![], 2)]
    );
    assert_eq!(&text[targets[0].name_range.as_usize()], "a");
    assert_eq!(&text[targets[0].callee_range.as_usize()], "cc_library");
    assert_eq!(targets[0].call_range.start, 0);
}

#[test]
fn path_at_finds_innermost_nodes() {
    let text = "def f(a = 1):\n    return g(x, y = [1, h(2)])\n";
    let p = parse(text);
    let off = text.find("h(2)").unwrap() as u32 + 2; // on `2`
    let path = query::path_at(&p.file, off);
    let kinds: Vec<String> = path
        .iter()
        .map(|n| match n {
            NodeRef::Stmt(s) => format!("stmt {}", text[s.range().as_usize()].split_whitespace().next().unwrap()),
            NodeRef::Expr(e) => format!("expr {}", &text[e.range().as_usize()]),
            NodeRef::Arg(a) => format!("arg {}", &text[a.range().as_usize()]),
            NodeRef::Param(p) => format!("param {}", &text[p.range.as_usize()]),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "stmt def",
            "stmt return",
            "expr g(x, y = [1, h(2)])",
            "arg y = [1, h(2)]",
            "expr [1, h(2)]",
            "expr h(2)",
            "arg 2",
            "expr 2"
        ]
    );
    // A caret right after a name is inside it.
    let path = query::path_at(&p.file, text.find("x,").unwrap() as u32 + 1);
    assert!(matches!(path.last(), Some(NodeRef::Expr(crate::ast::Expr::Ident(i))) if i.name == "x"));
    let path = query::path_at(&p.file, 8);
    assert!(matches!(path.last(), Some(NodeRef::Param(_))));
    assert!(query::path_at(&p.file, text.len() as u32 + 5).is_empty());
}

#[test]
fn selection_ranges_grow_with_string_content_step() {
    let text = "cc_library(\n    name = \"lib\",\n)\n";
    let p = parse(text);
    let off = text.find("lib\"").unwrap() as u32 + 1;
    let sel: Vec<&str> = selection_ranges(&p, text, off).into_iter().map(|r| &text[r.as_usize()]).collect();
    assert_eq!(
        sel,
        [
            "lib",
            "\"lib\"",
            "name = \"lib\"",
            "\n    name = \"lib\",\n",
            "(\n    name = \"lib\",\n)",
            "cc_library(\n    name = \"lib\",\n)",
            text
        ]
    );
    let sel = selection_ranges(&p, text, 2);
    assert_eq!(&text[sel[0].as_usize()], "cc_library");
    let sel = selection_ranges(&parse(""), "", 0);
    assert_eq!(sel, [TextRange::empty(0)]);
}
