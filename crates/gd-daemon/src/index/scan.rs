//! A fast, total Starlark scanner for the T0 walk (docs/DESIGN-v3-daemon.md §5.4.1): `load()` statements (exact,
//! static: only top-level statements may load) and, in BUILD files, top-level calls with a literal `name = "…"`
//! argument (hint targets, kind = callee name).
//!
//! The design names `gd-starlark-syntax` for this; gd-daemon does not depend on it and adding the dependency would
//! change `Cargo.lock` (owned by the integrator), so this is a byte scanner with the same lexical rules for what it
//! reads (comments, the four string quotings with `r`/`b` prefixes and escapes, bracket depth, line continuations).
//! It never panics and is linear in the input; malformed input yields fewer results, never wrong ones for the
//! well-formed parts that precede the damage.

/// A top-level call with a literal name (a hint target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintCall {
    /// `name = "…"`.
    pub name: String,
    /// Callee as written (`cc_library`, `native.genrule`, `my_macro`).
    pub kind: String,
    /// 1-based line of the callee.
    pub line: u32,
}

/// What [`scan`] found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scanned {
    /// First argument of every top-level `load(…)`, as written (a label, possibly relative).
    pub loads: Vec<String>,
    /// Top-level calls with a literal `name` (only when asked for).
    pub calls: Vec<HintCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Str(String),
    Open(u8),
    Close,
    Eq,
    Comma,
    Newline,
    Other,
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
    line: u32,
    depth: u32,
    /// The next token starts a logical line (column 0 matters for "top level").
    at_line_start: bool,
}

/// A token with its position facts.
struct Lexed {
    tok: Tok,
    line: u32,
    /// Depth before the token.
    depth: u32,
    /// First token of a logical line in column 0.
    top: bool,
}

impl<'a> Lexer<'a> {
    fn new(s: &'a [u8]) -> Self {
        Lexer { s, i: 0, line: 1, depth: 0, at_line_start: true }
    }

    fn peek(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    /// Reads a string body after the prefix; `self.i` is at the opening quote.
    fn string(&mut self, raw: bool) -> String {
        let q = self.peek(0);
        let triple = self.peek(1) == q && self.peek(2) == q;
        self.i += if triple { 3 } else { 1 };
        let mut out: Vec<u8> = Vec::new();
        while self.i < self.s.len() {
            let c = self.peek(0);
            if c == b'\\' {
                let n = self.peek(1);
                if n == b'\n' {
                    self.line += 1;
                }
                if raw {
                    out.push(c);
                    if n != 0 {
                        out.push(n);
                    }
                } else {
                    match n {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'\n' => {}
                        0 => {}
                        other => out.push(other),
                    }
                }
                self.i += 2;
                continue;
            }
            if c == q && (!triple || (self.peek(1) == q && self.peek(2) == q)) {
                self.i += if triple { 3 } else { 1 };
                return String::from_utf8_lossy(&out).into_owned();
            }
            if c == b'\n' {
                self.line += 1;
                if !triple {
                    // Unterminated single-quoted string: ends at the line end (Starlark reports an error).
                    return String::from_utf8_lossy(&out).into_owned();
                }
            }
            out.push(c);
            self.i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn next(&mut self) -> Option<Lexed> {
        loop {
            let c = self.peek(0);
            if self.i >= self.s.len() {
                return None;
            }
            match c {
                b' ' | b'\t' | b'\r' | 0x0c => {
                    self.i += 1;
                    self.at_line_start = false;
                }
                b'#' => {
                    while self.i < self.s.len() && self.peek(0) != b'\n' {
                        self.i += 1;
                    }
                }
                b'\\' if self.peek(1) == b'\n' => {
                    self.i += 2;
                    self.line += 1;
                }
                b'\n' => {
                    self.i += 1;
                    let line = self.line;
                    self.line += 1;
                    let was = self.at_line_start;
                    self.at_line_start = true;
                    if self.depth == 0 && !was {
                        return Some(Lexed { tok: Tok::Newline, line, depth: 0, top: false });
                    }
                }
                _ => break,
            }
        }
        let top = self.at_line_start && self.depth == 0;
        self.at_line_start = false;
        let line = self.line;
        let depth = self.depth;
        let c = self.peek(0);
        let tok = match c {
            b'(' | b'[' | b'{' => {
                self.i += 1;
                self.depth += 1;
                Tok::Open(c)
            }
            b')' | b']' | b'}' => {
                self.i += 1;
                self.depth = self.depth.saturating_sub(1);
                Tok::Close
            }
            b'=' if self.peek(1) != b'=' => {
                self.i += 1;
                Tok::Eq
            }
            b',' => {
                self.i += 1;
                Tok::Comma
            }
            b'"' | b'\'' => Tok::Str(self.string(false)),
            _ if c.is_ascii_alphabetic() || c == b'_' => {
                // String prefixes r, b, rb, br (any case).
                let mut j = 0;
                while j < 2 && matches!(self.peek(j), b'r' | b'R' | b'b' | b'B') {
                    j += 1;
                }
                if j > 0 && matches!(self.peek(j), b'"' | b'\'') {
                    let raw = (0..j).any(|k| matches!(self.peek(k), b'r' | b'R'));
                    self.i += j;
                    Tok::Str(self.string(raw))
                } else {
                    let start = self.i;
                    while self.i < self.s.len()
                        && (self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' || self.peek(0) == b'.')
                    {
                        self.i += 1;
                    }
                    Tok::Ident(String::from_utf8_lossy(self.s.get(start..self.i).unwrap_or_default()).into_owned())
                }
            }
            _ => {
                // Any other byte (operators, digits, non-ASCII): one token per byte run of non-structural bytes.
                self.i += 1;
                while self.i < self.s.len() {
                    let d = self.peek(0);
                    if d.is_ascii_whitespace()
                        || matches!(d, b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b'\'' | b'#' | b',' | b'\\')
                        || (d == b'=' && self.peek(1) != b'=')
                        || d.is_ascii_alphabetic()
                        || d == b'_'
                    {
                        break;
                    }
                    self.i += 1;
                }
                Tok::Other
            }
        };
        Some(Lexed { tok, line, depth, top })
    }
}

/// Scans `text`. `want_calls`: also collect hint calls (BUILD files).
pub fn scan(text: &[u8], want_calls: bool) -> Scanned {
    let mut lx = Lexer::new(text);
    let mut out = Scanned::default();
    // State of the current top-level statement.
    enum St {
        Idle,
        /// `callee` seen at the top; waiting for `(`.
        Callee {
            name: String,
            line: u32,
        },
        /// Inside the call's parentheses (depth 1 = argument level).
        InCall {
            callee: String,
            line: u32,
            arg_start: bool,
            pending: Option<String>,
        },
        /// Skip until the statement ends.
        Skip,
    }
    let mut st = St::Idle;
    let mut guard = 0usize;
    while let Some(t) = lx.next() {
        guard += 1;
        if guard > text.len() + 16 {
            break;
        }
        if t.tok == Tok::Newline {
            st = St::Idle;
            continue;
        }
        st = match st {
            St::Idle | St::Skip if t.top => match &t.tok {
                Tok::Ident(n) => St::Callee { name: n.clone(), line: t.line },
                _ => St::Skip,
            },
            St::Idle => St::Skip,
            St::Skip => St::Skip,
            St::Callee { name, line } => match t.tok {
                Tok::Open(b'(') => St::InCall { callee: name, line, arg_start: true, pending: None },
                _ => St::Skip,
            },
            St::InCall { callee, line, arg_start, pending } => {
                if t.depth == 0 {
                    // The call's closing parenthesis (or an unbalanced close).
                    St::Skip
                } else if t.depth == 1 {
                    match t.tok {
                        Tok::Str(s) if callee == "load" && arg_start && out_load_pending(&out, line) => {
                            out.loads.push(s);
                            St::InCall { callee, line: u32::MAX, arg_start: false, pending: None }
                        }
                        Tok::Ident(id) if arg_start => St::InCall { callee, line, arg_start: false, pending: Some(id) },
                        Tok::Eq => St::InCall { callee, line, arg_start: false, pending },
                        Tok::Str(s) if pending.as_deref() == Some("name") => {
                            if want_calls && callee != "load" && line != u32::MAX && !callee.contains("load") {
                                out.calls.push(HintCall { name: s, kind: callee.clone(), line });
                                St::InCall { callee, line: u32::MAX, arg_start: false, pending: None }
                            } else {
                                St::InCall { callee, line, arg_start: false, pending: None }
                            }
                        }
                        Tok::Comma => St::InCall { callee, line, arg_start: true, pending: None },
                        _ => St::InCall { callee, line, arg_start: false, pending: None },
                    }
                } else {
                    // Nested brackets: keep the state (a `name` inside a nested call is not the call's name).
                    St::InCall { callee, line, arg_start: false, pending: if t.depth >= 2 { None } else { pending } }
                }
            }
        };
    }
    out
}

/// The string literals of `text` in order, at most `max` (for `buildfile.prefetch`: labels written in a file).
pub fn string_literals(text: &[u8], max: usize) -> Vec<String> {
    let mut lx = Lexer::new(text);
    let mut out = Vec::new();
    let mut guard = 0usize;
    while let Some(t) = lx.next() {
        guard += 1;
        if guard > text.len() + 16 || out.len() >= max {
            break;
        }
        if let Tok::Str(s) = t.tok {
            out.push(s);
        }
    }
    out
}

/// A `load` call records its first string only once (its `line` is set to `u32::MAX` after).
fn out_load_pending(_out: &Scanned, line: u32) -> bool {
    line != u32::MAX
}

/// The canonical label of a `load()` argument written in package `pkg` of the main repository: `:x.bzl` →
/// `//pkg:x.bzl`, `//a:b.bzl` unchanged, `@//a:b` / `@@//a:b` → `//a:b`, `@repo//a:b` kept, a bare `x.bzl`
/// (pre-label syntax) → `//pkg:x.bzl`. `None` for an empty or unusable argument.
pub fn load_label(arg: &str, pkg: &str) -> Option<String> {
    let a = arg.trim();
    if a.is_empty() || a.contains(['\n', '\0', ' ']) {
        return None;
    }
    if let Some(r) = a.strip_prefix("@@//").or_else(|| a.strip_prefix("@//")) {
        return Some(format!("//{r}"));
    }
    if a.starts_with("//") || a.starts_with('@') {
        return Some(a.to_string());
    }
    let name = a.strip_prefix(':').unwrap_or(a);
    Some(format!("//{pkg}:{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(t: &str) -> Vec<(String, String, u32)> {
        scan(t.as_bytes(), true).calls.into_iter().map(|c| (c.name, c.kind, c.line)).collect()
    }

    #[test]
    fn loads_and_calls() {
        let t = r#"load("//tools:defs.bzl", "bin", "lib")
load(
    ":local.bzl",
    _x = "y",
)

package(default_visibility = ["//visibility:public"])

lib(
    name = "a",
    srcs = glob(["*.go"]),
    deps = [":b"] + select({"//c": [":d"]}),
)

bin(name = 'b', srcs = ["b.go"])
native.genrule(
    srcs = [],
    name = "g",
)
config_setting(name = "opt", values = {"name": "x"})
exports_files(["defs.bzl"])
"#;
        let s = scan(t.as_bytes(), true);
        assert_eq!(s.loads, vec!["//tools:defs.bzl".to_string(), ":local.bzl".to_string()]);
        assert_eq!(
            calls(t),
            vec![
                ("a".into(), "lib".into(), 9),
                ("b".into(), "bin".into(), 15),
                ("g".into(), "native.genrule".into(), 16),
                ("opt".into(), "config_setting".into(), 20),
            ]
        );
    }

    #[test]
    fn only_top_level() {
        let t = "def m(name):\n    native.cc_library(name = name)\n    lib(name = \"inner\")\n\nif True:\n  load(\"//x:y.bzl\", \"z\")\n";
        let s = scan(t.as_bytes(), true);
        assert!(s.loads.is_empty(), "{:?}", s.loads);
        assert!(s.calls.is_empty(), "{:?}", s.calls);
    }

    #[test]
    fn strings_comments_and_continuations() {
        let t = "# load(\"//no:no.bzl\")\nx = \"\"\"\nload(\"//no:x.bzl\")\nlib(name = \"no\")\n\"\"\"\nload(r'//a:b.bzl', 'c') # ok\nlib(name = 'q\\'s', \\\n  srcs = [])\nlib(name = b\"bytes\")\n";
        let s = scan(t.as_bytes(), true);
        assert_eq!(s.loads, vec!["//a:b.bzl".to_string()]);
        assert_eq!(s.calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["q's", "bytes"]);
        assert_eq!(s.calls[0].line, 7);
    }

    #[test]
    fn name_must_be_a_literal_keyword_argument() {
        let t = "lib(\"name\", srcs = [x(name = \"nested\")])\nlib(name = NAME)\nlib(name = \"a\" + \"b\")\nlib(x = 1, name = \"ok\")\n";
        let names: Vec<String> = calls(t).into_iter().map(|c| c.0).collect();
        // `"a" + "b"`: the first literal is taken (Bazel would evaluate it to "ab"; a hint is only a hint).
        assert_eq!(names, vec!["a".to_string(), "ok".to_string()]);
    }

    #[test]
    fn calls_not_collected_without_asking() {
        assert!(scan(b"lib(name = \"a\")\n", false).calls.is_empty());
    }

    #[test]
    fn total_on_garbage() {
        let inputs: &[&[u8]] = &[
            b"",
            b"(((((",
            b")))))",
            b"load(",
            b"load(\"",
            b"\"\"\"",
            b"lib(name = \"x",
            b"\\",
            b"\xff\xfe(name=\"\xff\")",
            b"lib(name\n=\n\"ok\")",
        ];
        for i in inputs {
            let _ = scan(i, true);
        }
        let mut big = Vec::new();
        for k in 0..2000u32 {
            big.extend_from_slice(format!("lib(name = \"t{k}\", deps = [\":a\"])\n").as_bytes());
        }
        assert_eq!(scan(&big, true).calls.len(), 2000);
    }

    #[test]
    fn literals() {
        let t = b"lib(name = \"a\", deps = [\":b\", '//c:d'])  # \"no\"\n";
        assert_eq!(string_literals(t, 10), vec!["a".to_string(), ":b".into(), "//c:d".into()]);
        assert_eq!(string_literals(t, 2).len(), 2);
    }

    #[test]
    fn load_labels() {
        assert_eq!(load_label(":x.bzl", "a/b").as_deref(), Some("//a/b:x.bzl"));
        assert_eq!(load_label("x.bzl", "").as_deref(), Some("//:x.bzl"));
        assert_eq!(load_label("//t:d.bzl", "a").as_deref(), Some("//t:d.bzl"));
        assert_eq!(load_label("@//t:d.bzl", "a").as_deref(), Some("//t:d.bzl"));
        assert_eq!(load_label("@@//t:d.bzl", "a").as_deref(), Some("//t:d.bzl"));
        assert_eq!(load_label("@rules_cc//cc:defs.bzl", "a").as_deref(), Some("@rules_cc//cc:defs.bzl"));
        assert_eq!(load_label("", "a"), None);
    }
}
