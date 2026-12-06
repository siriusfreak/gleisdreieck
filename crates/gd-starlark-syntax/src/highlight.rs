//! Lexical highlighting (HG `StarlarkSyntaxHighlighter` + the lexical part of `StarlarkSemanticHighlighting`),
//! mapped to the OpenIDEA syntax-provider kinds (DESIGN §4.7.1).
//!
//! Token-level rules with a one-token look-around: keywords (`None/True/False` → constant; reserved Python words are
//! not coloured, as in HG), strings with escape sequences, numbers, comments, docstrings, `def` names, called names
//! (known builtins separately), attributes after `.`, named arguments, the soft keyword `type`, operators and
//! punctuation. Plain names get no token.
use crate::lexer::{self, Kw, Op, Token, TokenKind as T};
use gd_core::TextRange;

/// Lexical highlight kinds (a subset of the SDK syntax-provider kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HlKind {
    /// Keywords.
    Keyword,
    /// String and bytes literals.
    String,
    /// Special parts of strings (unused by the lexical highlighter; reserved for injections).
    StringSpecial,
    /// Escape sequences in strings.
    Escape,
    /// Numbers.
    Number,
    /// `None`, `True`, `False`.
    Constant,
    /// Comments.
    Comment,
    /// Docstrings.
    DocComment,
    /// The name of a `def`.
    Function,
    /// A called name.
    FunctionCall,
    /// A called Starlark/Bazel builtin.
    Builtin,
    /// Variables (unused by the lexical highlighter).
    Variable,
    /// An attribute after `.`.
    Property,
    /// A named argument / parameter default name (`name = …` inside parentheses).
    Attribute,
    /// Operators.
    Operator,
    /// Brackets, separators, `.`.
    Punctuation,
}

impl HlKind {
    /// The exact syntax-provider kind string (`"keyword"`, `"string-special"`, …).
    pub fn as_sdk_str(self) -> &'static str {
        match self {
            HlKind::Keyword => "keyword",
            HlKind::String => "string",
            HlKind::StringSpecial => "string-special",
            HlKind::Escape => "escape",
            HlKind::Number => "number",
            HlKind::Constant => "constant",
            HlKind::Comment => "comment",
            HlKind::DocComment => "doc-comment",
            HlKind::Function => "function",
            HlKind::FunctionCall => "function-call",
            HlKind::Builtin => "builtin",
            HlKind::Variable => "variable",
            HlKind::Property => "property",
            HlKind::Attribute => "attribute",
            HlKind::Operator => "operator",
            HlKind::Punctuation => "punctuation",
        }
    }
}

/// A highlighted range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HlToken {
    /// Range.
    pub range: TextRange,
    /// Kind.
    pub kind: HlKind,
}

/// Global functions of the Starlark language and of Bazel's BUILD/.bzl/MODULE environments that get the `builtin`
/// colour when called (sorted for binary search).
const BUILTINS: &[&str] = &[
    "Label",
    "abs",
    "all",
    "any",
    "archive_override",
    "aspect",
    "bazel_dep",
    "bool",
    "bytes",
    "configuration_field",
    "depset",
    "dict",
    "dir",
    "enumerate",
    "existing_rule",
    "existing_rules",
    "exports_files",
    "fail",
    "float",
    "getattr",
    "git_override",
    "glob",
    "hasattr",
    "hash",
    "include",
    "int",
    "len",
    "licenses",
    "list",
    "local_path_override",
    "macro",
    "max",
    "min",
    "module",
    "module_extension",
    "multiple_version_override",
    "package",
    "package_group",
    "package_name",
    "print",
    "provider",
    "range",
    "register_execution_platforms",
    "register_toolchains",
    "repository_name",
    "repository_rule",
    "repr",
    "reversed",
    "rule",
    "select",
    "set",
    "single_version_override",
    "sorted",
    "str",
    "struct",
    "subpackages",
    "tag_class",
    "tuple",
    "type",
    "use_extension",
    "use_repo",
    "use_repo_rule",
    "visibility",
    "workspace",
    "zip",
];

/// Whether `name` is a known Starlark/Bazel global function.
pub fn is_builtin_function(name: &str) -> bool {
    BUILTINS.binary_search(&name).is_ok()
}

fn push(out: &mut Vec<HlToken>, range: TextRange, kind: HlKind) {
    if !range.is_empty() {
        out.push(HlToken { range, kind });
    }
}

/// String token split into string parts and escape sequences.
fn push_string(out: &mut Vec<HlToken>, text: &str, tok: &Token) {
    let Some(info) = lexer::string_info(text, tok) else {
        push(out, tok.range, HlKind::String);
        return;
    };
    let Some(content) = text.get(info.content.as_usize()) else {
        push(out, tok.range, HlKind::String);
        return;
    };
    if info.raw || !content.contains('\\') {
        push(out, tok.range, HlKind::String);
        return;
    }
    let base = info.content.start;
    let mut seg_start = tok.range.start;
    let b = content.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b.get(i) == Some(&b'\\')
            && let Some((n, _)) = lexer::escape_at(content, i)
        {
            let es = base + i as u32;
            push(out, TextRange::new(seg_start, es), HlKind::String);
            push(out, TextRange::new(es, es + n as u32), HlKind::Escape);
            seg_start = es + n as u32;
            i += n;
            continue;
        }
        i += 1;
    }
    push(out, TextRange::new(seg_start, tok.range.end), HlKind::String);
}

/// Lexical highlights; sorted, non-overlapping, non-empty.
pub fn highlights(text: &str) -> Vec<HlToken> {
    let tokens = lexer::lex(text);
    // Significant tokens with a "starts a new physical line" flag.
    let mut sig: Vec<(Token, bool)> = Vec::with_capacity(tokens.len() / 2);
    let mut nl = true;
    for t in &tokens {
        match t.kind {
            T::Newline => nl = true,
            T::Whitespace | T::LineContinuation => {}
            _ => {
                sig.push((*t, nl));
                nl = false;
            }
        }
    }
    let kind_at = |i: Option<usize>| i.and_then(|i| sig.get(i)).map(|(t, _)| t.kind);
    let mut out = Vec::with_capacity(sig.len());
    let mut brackets: Vec<T> = Vec::new();
    // Index of the `:` that ends a `def` header (a docstring may follow), and whether a def header is open.
    let mut def_header = false;
    let mut def_colon: Option<usize> = None;
    // Index into `sig` of the previous / next non-comment token.
    let mut prev_code: Option<usize> = None;
    for (i, (t, at_line_start)) in sig.iter().enumerate() {
        let (t, at_line_start) = (*t, *at_line_start);
        if t.kind == T::Comment {
            push(&mut out, t.range, HlKind::Comment);
            continue;
        }
        let next_code = (i + 1..sig.len()).find(|&j| kind_at(Some(j)) != Some(T::Comment));
        let next = kind_at(next_code);
        let prev = kind_at(prev_code);
        let word = text.get(t.range.as_usize()).unwrap_or("");
        let kind = match t.kind {
            T::Keyword(Kw::None | Kw::True | Kw::False) => Some(HlKind::Constant),
            T::Keyword(k) => {
                if k == Kw::Def {
                    def_header = true;
                }
                Some(HlKind::Keyword)
            }
            T::ReservedKeyword(_) | T::BadChar => None,
            T::Int | T::Float => Some(HlKind::Number),
            T::String | T::Bytes => {
                let next_on_new_line = next_code.and_then(|j| sig.get(j)).is_none_or(|(_, nl)| *nl);
                let doc_position =
                    prev_code.is_none() || (def_colon.is_some() && prev_code == def_colon && at_line_start);
                if doc_position && next_on_new_line && t.kind == T::String {
                    push(&mut out, t.range, HlKind::DocComment);
                } else {
                    push_string(&mut out, text, &t);
                }
                None
            }
            T::Ident => {
                if prev == Some(T::Keyword(Kw::Def)) {
                    Some(HlKind::Function)
                } else if word == "type"
                    && next == Some(T::Ident)
                    && at_line_start
                    && matches!(kind_at(next_code.map(|j| j + 1)), Some(T::Op(Op::Assign) | T::LBracket))
                {
                    Some(HlKind::Keyword)
                } else if next == Some(T::LParen) {
                    if prev != Some(T::Dot) && is_builtin_function(word) {
                        Some(HlKind::Builtin)
                    } else {
                        Some(HlKind::FunctionCall)
                    }
                } else if prev == Some(T::Dot) {
                    Some(HlKind::Property)
                } else if next == Some(T::Op(Op::Assign)) && brackets.last() == Some(&T::LParen) {
                    Some(HlKind::Attribute)
                } else {
                    None
                }
            }
            T::Op(_) | T::Arrow => Some(HlKind::Operator),
            T::LParen | T::LBracket | T::LBrace => {
                brackets.push(t.kind);
                Some(HlKind::Punctuation)
            }
            T::RParen | T::RBracket | T::RBrace => {
                brackets.pop();
                Some(HlKind::Punctuation)
            }
            T::Colon => {
                if def_header && brackets.is_empty() {
                    def_header = false;
                    def_colon = Some(i);
                }
                Some(HlKind::Punctuation)
            }
            T::Comma | T::Semicolon | T::Dot | T::Ellipsis => Some(HlKind::Punctuation),
            _ => None,
        };
        if let Some(k) = kind {
            push(&mut out, t.range, k);
        }
        prev_code = Some(i);
    }
    out
}
