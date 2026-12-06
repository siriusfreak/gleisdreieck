//! Java / Kotlin / Scala gutter scanner (§4.5.2): `@Test`-style methods and their classes (JUnit 4/5, kotlin.test),
//! JUnit 3 `testX` methods of `TestCase` subclasses, and `main`. Class names are JVM binary names
//! (`com.x.Outer$Inner`), which is what `test_class`/`main_class` hold (HG `JvmEntryPointMatcher`).

use super::lex::{Flavor, Tok, Token, tokenize};
use super::{Entry, EntryKind};

const TEST_ANNOTATIONS: &[&str] = &["Test", "ParameterizedTest", "RepeatedTest", "TestFactory", "TestTemplate"];
const CLASS_KEYWORDS: &[&str] = &["class", "interface", "enum", "record", "object", "trait"];

/// Whether `kw` declares a type in `flavor` (`record` is Java, `object` Kotlin/Scala, `trait` Scala).
fn declares_type(kw: &str, flavor: Flavor) -> bool {
    match kw {
        "class" | "interface" | "enum" => true,
        "record" => flavor == Flavor::Java,
        "object" => matches!(flavor, Flavor::Kotlin | Flavor::Scala),
        "trait" => flavor == Flavor::Scala,
        _ => false,
    }
}
const NOT_A_NAME: &[&str] = &[
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "synchronized",
    "return",
    "new",
    "throw",
    "else",
    "try",
    "do",
    "assert",
    "super",
    "this",
    "when",
    "constructor",
    "init",
    "extends",
    "implements",
];

struct Frame {
    /// `None` for an object without a usable name.
    name: String,
    body_depth: usize,
    line: u32,
    junit3: bool,
    has_tests: bool,
    is_object: bool,
}

struct Pending {
    name: Option<String>,
    line: u32,
    paren: usize,
    junit3: bool,
    is_object: bool,
    /// Only classes declared at member level (or top level) get a frame; local classes are skipped.
    member: bool,
}

pub(crate) fn scan(text: &str, flavor: Flavor) -> Vec<Entry> {
    let toks = tokenize(text, flavor);
    let mut s = Scanner { toks: &toks, flavor, package: String::new(), frames: Vec::new(), out: Vec::new() };
    s.run();
    s.out.sort_by_key(|a| a.line);
    s.out
}

struct Scanner<'a> {
    toks: &'a [Token],
    flavor: Flavor,
    package: String,
    frames: Vec<Frame>,
    out: Vec<Entry>,
}

impl Scanner<'_> {
    fn tok(&self, i: usize) -> Option<&Token> {
        self.toks.get(i)
    }

    fn ident(&self, i: usize) -> Option<&str> {
        self.tok(i).and_then(Token::ident)
    }

    fn punct(&self, i: usize, c: char) -> bool {
        self.tok(i).is_some_and(|t| t.is_punct(c))
    }

    /// Index after a balanced `(…)`/`<…>` group starting at `i` (`i` itself when there is none).
    fn skip_group(&self, i: usize, open: char, close: char) -> usize {
        if !self.punct(i, open) {
            return i;
        }
        let mut depth = 0usize;
        let mut j = i;
        while let Some(t) = self.tok(j) {
            if t.is_punct(open) {
                depth += 1;
            } else if t.is_punct(close) {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j + 1;
                }
            }
            j += 1;
        }
        j
    }

    fn binary_name(&self) -> String {
        let nested: Vec<&str> = self.frames.iter().map(|f| f.name.as_str()).collect();
        let inner = nested.join("$");
        if self.package.is_empty() { inner } else { format!("{}.{inner}", self.package) }
    }

    fn run(&mut self) {
        let mut depth = 0usize;
        let mut paren = 0usize;
        let mut annotations: Vec<String> = Vec::new();
        let mut pending: Option<Pending> = None;
        // Tokens of the current member declaration (since the last `;`, `{` or `}`) – for `static`, `void`, …
        let mut stmt_start = 0usize;
        let mut i = 0usize;
        while let Some(t) = self.tok(i) {
            match &t.tok {
                Tok::Punct('@') => {
                    // `@Foo`, `@org.junit.Test`, `@Foo(...)`, `@file:JvmName(...)`; `@interface` declares a type.
                    if self.ident(i + 1) == Some("interface") {
                        i += 1;
                        continue;
                    }
                    let mut j = i + 1;
                    let mut last = None;
                    while let Some(id) = self.ident(j) {
                        last = Some(id.to_string());
                        j += 1;
                        if (self.punct(j, '.') || self.punct(j, ':')) && self.ident(j + 1).is_some() {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if let Some(name) = last {
                        annotations.push(name);
                    }
                    i = self.skip_group(j, '(', ')');
                    continue;
                }
                Tok::Punct('(') => paren += 1,
                Tok::Punct(')') => paren = paren.saturating_sub(1),
                Tok::Punct(';') if paren == 0 => {
                    if pending.as_ref().is_some_and(|p| p.paren == paren) {
                        pending = None;
                    }
                    annotations.clear();
                    stmt_start = i + 1;
                }
                Tok::Punct('{') => {
                    if let Some(p) = pending.take_if(|p| p.paren == paren)
                        && let (Some(name), true) = (p.name, p.member)
                    {
                        self.frames.push(Frame {
                            name,
                            body_depth: depth + 1,
                            line: p.line,
                            junit3: p.junit3,
                            has_tests: false,
                            is_object: p.is_object,
                        });
                    }
                    depth += 1;
                    annotations.clear();
                    stmt_start = i + 1;
                }
                Tok::Punct('}') => {
                    depth = depth.saturating_sub(1);
                    while self.frames.last().is_some_and(|f| f.body_depth > depth) {
                        self.close_frame();
                    }
                    annotations.clear();
                    stmt_start = i + 1;
                }
                Tok::Ident(id) => {
                    let id = id.as_str();
                    let member_level = match self.frames.last() {
                        Some(f) => depth == f.body_depth,
                        None => depth == 0,
                    };
                    if id == "package" && depth == 0 && self.frames.is_empty() {
                        let (pkg, next) = self.dotted(i + 1);
                        self.package = pkg;
                        i = next;
                        continue;
                    }
                    if declares_type(id, self.flavor) && !self.is_member_access(i) && paren == 0 {
                        let companion = i > 0 && self.ident(i - 1) == Some("companion");
                        let declared = self.ident(i + 1).filter(|n| !CLASS_KEYWORDS.contains(n)).map(str::to_string);
                        // Skip the name token only when there is one: `companion object {` / `object {` must not
                        // swallow the `{` (the body depth would drift and close the enclosing class early).
                        let skip = if declared.is_some() { 2 } else { 1 };
                        let name = match declared {
                            Some(n) => Some(n),
                            None if companion => Some("Companion".to_string()),
                            None => None,
                        };
                        pending = Some(Pending {
                            name,
                            line: t.line,
                            paren,
                            junit3: false,
                            is_object: id == "object",
                            member: member_level,
                        });
                        annotations.clear();
                        i += skip;
                        continue;
                    }
                    if let Some(p) = pending.as_mut() {
                        if id == "TestCase" && paren == p.paren {
                            p.junit3 = true;
                        }
                        if id == "fun" || id == "def" {
                            pending = None;
                        }
                    }
                    if member_level
                        && paren == 0
                        && pending.is_none()
                        && let Some((name, name_line, open)) = self.method_at(i)
                    {
                        let stmt: Vec<String> =
                            (stmt_start..i).filter_map(|k| self.ident(k).map(str::to_string)).collect();
                        self.method(&name, name_line, open, &annotations, &stmt, depth);
                        annotations.clear();
                        i = open;
                        continue;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        while !self.frames.is_empty() {
            self.close_frame();
        }
    }

    /// `a.b.c` from `i`; returns the dotted name and the next index.
    fn dotted(&self, mut i: usize) -> (String, usize) {
        let mut parts = Vec::new();
        while let Some(id) = self.ident(i) {
            parts.push(id.to_string());
            i += 1;
            if self.punct(i, '.') && self.ident(i + 1).is_some() {
                i += 1;
            } else {
                break;
            }
        }
        (parts.join("."), i)
    }

    /// `Foo.class`, `Foo::class`.
    fn is_member_access(&self, i: usize) -> bool {
        i > 0 && (self.punct(i - 1, '.') || self.punct(i - 1, ':'))
    }

    /// A method declaration whose name or `fun`/`def` keyword is at `i`: `(name, line of name, index of '(')`.
    fn method_at(&self, i: usize) -> Option<(String, u32, usize)> {
        match self.flavor {
            Flavor::Kotlin | Flavor::Scala => {
                let kw = if self.flavor == Flavor::Kotlin { "fun" } else { "def" };
                if self.ident(i) != Some(kw) {
                    return None;
                }
                let mut j = self.skip_group(i + 1, '<', '>');
                // receiver `String.` / `Foo<T>.`
                let mut name;
                loop {
                    let id = self.ident(j)?;
                    if self.flavor == Flavor::Kotlin && id == "interface" {
                        return None;
                    }
                    let tok = self.tok(j)?;
                    name = (id.to_string(), tok.line);
                    j = self.skip_group(j + 1, '<', '>');
                    if self.punct(j, '.') {
                        j += 1;
                        continue;
                    }
                    break;
                }
                let (n, l) = name;
                if self.punct(j, '(') {
                    return Some((n, l, j));
                }
                // Scala `def name: T = …` / `def name = …` (no parameter list)
                if self.flavor == Flavor::Scala {
                    return Some((n, l, j));
                }
                None
            }
            _ => {
                let id = self.ident(i)?;
                if !self.punct(i + 1, '(') || NOT_A_NAME.contains(&id) || i == 0 {
                    return None;
                }
                // The token before the name must end a type: `void`, `Foo`, `>`, `]`.
                let prev = self.tok(i - 1)?;
                let type_end = match &prev.tok {
                    Tok::Ident(p) => !matches!(p.as_str(), "new" | "return" | "throw" | "else" | "case"),
                    Tok::Punct('>') | Tok::Punct(']') => true,
                    _ => false,
                };
                if !type_end {
                    return None;
                }
                let line = self.tok(i)?.line;
                Some((id.to_string(), line, i + 1))
            }
        }
    }

    fn method(&mut self, name: &str, line: u32, open: usize, annotations: &[String], stmt: &[String], depth: usize) {
        let has = |w: &str| stmt.iter().any(|s| s == w);
        let no_params = self.punct(open, '(') && self.punct(open + 1, ')');
        let is_main = name == "main"
            && match self.flavor {
                Flavor::Java => has("static") || (has("void") && self.frames.len() <= 1),
                Flavor::Kotlin => {
                    depth == 0
                        || annotations.iter().any(|a| a == "JvmStatic")
                        || self.frames.last().is_some_and(|f| f.is_object)
                }
                _ => self.frames.last().is_some_and(|f| f.is_object) || depth == 0,
            };
        if is_main {
            self.out.push(Entry { line, kind: EntryKind::Main });
            return;
        }
        let Some(frame) = self.frames.last() else { return };
        let annotated = annotations.iter().any(|a| TEST_ANNOTATIONS.contains(&a.as_str()));
        let junit3 = frame.junit3 && name.starts_with("test") && no_params && !has("static") && !has("private");
        if !(annotated || junit3) {
            return;
        }
        let fqcn = self.binary_name();
        self.out.push(Entry { line, kind: EntryKind::TestMethod { fqcn, method: name.to_string() } });
        for f in &mut self.frames {
            f.has_tests = true;
        }
    }

    fn close_frame(&mut self) {
        let fqcn = self.binary_name();
        let Some(f) = self.frames.pop() else { return };
        if f.has_tests || f.junit3 {
            self.out.push(Entry { line: f.line, kind: EntryKind::TestClass { fqcn } });
        }
    }
}
