//! A small tokenizer for the C-family languages the gutter scanners read (Java, Kotlin, Scala, Go, C/C++): comments
//! and preprocessor lines are skipped, string literals become one token, braces/parens are single punctuation tokens.
//! Every token carries its 0-based line. It never fails: unterminated constructs end at the end of the text.

/// Language flavour (comment nesting, string forms, identifier quoting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Java,
    Kotlin,
    Scala,
    Go,
    Cpp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// Identifier or keyword; Kotlin/Scala backtick identifiers without the backticks.
    Ident(String),
    /// String literal content (Go escapes decoded; others raw).
    Str(String),
    /// One ASCII punctuation character.
    Punct(char),
    /// Number or character literal (content irrelevant).
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub line: u32,
}

impl Token {
    pub(crate) fn is_punct(&self, c: char) -> bool {
        self.tok == Tok::Punct(c)
    }
    pub(crate) fn ident(&self) -> Option<&str> {
        match &self.tok {
            Tok::Ident(i) => Some(i),
            _ => None,
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

struct Cursor {
    chars: Vec<char>,
    pos: usize,
    line: u32,
}

impl Cursor {
    fn peek(&self, off: usize) -> Option<char> {
        self.chars.get(self.pos + off).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }
    fn starts_with(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(i, c)| self.peek(i) == Some(c))
    }
    fn skip_to_eol(&mut self) {
        while let Some(c) = self.peek(0) {
            if c == '\n' {
                break;
            }
            self.pos += 1;
        }
    }
}

/// Tokenizes `text`.
pub(crate) fn tokenize(text: &str, flavor: Flavor) -> Vec<Token> {
    let mut cur = Cursor { chars: text.chars().collect(), pos: 0, line: 0 };
    let mut out = Vec::new();
    let mut line_start = true;
    while let Some(c) = cur.peek(0) {
        let line = cur.line;
        if c == '\n' {
            cur.bump();
            line_start = true;
            continue;
        }
        if c.is_whitespace() {
            cur.bump();
            continue;
        }
        // Preprocessor directives (C/C++), with backslash continuation.
        if flavor == Flavor::Cpp && line_start && c == '#' {
            loop {
                cur.skip_to_eol();
                let continued = cur.pos > 0 && cur.chars.get(cur.pos.saturating_sub(1)) == Some(&'\\');
                if !continued || cur.bump().is_none() {
                    break;
                }
            }
            continue;
        }
        line_start = false;
        if cur.starts_with("//") {
            cur.skip_to_eol();
            continue;
        }
        if cur.starts_with("/*") {
            skip_block_comment(&mut cur, matches!(flavor, Flavor::Kotlin | Flavor::Scala));
            continue;
        }
        if c == '"' {
            let s = string_literal(&mut cur, flavor);
            out.push(Token { tok: Tok::Str(s), line });
            continue;
        }
        if flavor == Flavor::Cpp && (c == 'R' || c == 'L' || c == 'u' || c == 'U') && raw_cpp_prefix(&cur).is_some() {
            let s = raw_cpp_string(&mut cur);
            out.push(Token { tok: Tok::Str(s), line });
            continue;
        }
        if c == '`' {
            cur.bump();
            let mut s = String::new();
            while let Some(n) = cur.bump() {
                if n == '`' {
                    break;
                }
                if flavor != Flavor::Go && n == '\n' {
                    break;
                }
                s.push(n);
            }
            let tok = if flavor == Flavor::Go { Tok::Str(s) } else { Tok::Ident(s) };
            out.push(Token { tok, line });
            continue;
        }
        if c == '\'' {
            if char_literal(&mut cur) {
                out.push(Token { tok: Tok::Other, line });
            } else {
                cur.bump();
                out.push(Token { tok: Tok::Punct('\''), line });
            }
            continue;
        }
        if is_ident_start(c) {
            let mut s = String::new();
            while let Some(n) = cur.peek(0) {
                if !is_ident_char(n) {
                    break;
                }
                s.push(n);
                cur.bump();
            }
            out.push(Token { tok: Tok::Ident(s), line });
            continue;
        }
        if c.is_ascii_digit() {
            while let Some(n) = cur.peek(0) {
                if !(n.is_alphanumeric() || n == '_' || n == '.') {
                    break;
                }
                // `1..2` (Kotlin range) is two numbers and a `..`
                if n == '.' && cur.peek(1) == Some('.') {
                    break;
                }
                cur.bump();
            }
            out.push(Token { tok: Tok::Other, line });
            continue;
        }
        cur.bump();
        if c.is_ascii_punctuation() {
            out.push(Token { tok: Tok::Punct(c), line });
        }
    }
    out
}

fn skip_block_comment(cur: &mut Cursor, nested: bool) {
    cur.bump();
    cur.bump();
    let mut depth = 1usize;
    while cur.peek(0).is_some() {
        if cur.starts_with("*/") {
            cur.bump();
            cur.bump();
            depth -= 1;
            if depth == 0 || !nested {
                return;
            }
        } else if nested && cur.starts_with("/*") {
            cur.bump();
            cur.bump();
            depth += 1;
        } else {
            cur.bump();
        }
    }
}

/// `"…"` with escapes, or a triple-quoted text block / raw string (Java, Kotlin, Scala). Go escapes are decoded.
fn string_literal(cur: &mut Cursor, flavor: Flavor) -> String {
    let mut s = String::new();
    if flavor != Flavor::Go && flavor != Flavor::Cpp && cur.starts_with("\"\"\"") {
        for _ in 0..3 {
            cur.bump();
        }
        while cur.peek(0).is_some() {
            if cur.starts_with("\"\"\"") {
                // A raw string may end in more than three quotes; the last three close it.
                while cur.starts_with("\"\"\"\"") {
                    s.push('"');
                    cur.bump();
                }
                for _ in 0..3 {
                    cur.bump();
                }
                return s;
            }
            if let Some(c) = cur.bump() {
                s.push(c);
            }
        }
        return s;
    }
    cur.bump();
    while let Some(c) = cur.peek(0) {
        if c == '\n' {
            // Unterminated on this line: stop (never swallow the rest of the file).
            return s;
        }
        cur.bump();
        match c {
            '"' => return s,
            '\\' => {
                let Some(e) = cur.bump() else { return s };
                if flavor == Flavor::Go {
                    s.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                } else {
                    s.push('\\');
                    s.push(e);
                }
            }
            other => s.push(other),
        }
    }
    s
}

/// `R"delim(…)delim"` (optionally with an encoding prefix): the length of the prefix up to and including `"`.
fn raw_cpp_prefix(cur: &Cursor) -> Option<usize> {
    for p in ["R\"", "LR\"", "uR\"", "UR\"", "u8R\""] {
        if cur.starts_with(p) {
            return Some(p.chars().count());
        }
    }
    None
}

fn raw_cpp_string(cur: &mut Cursor) -> String {
    let n = raw_cpp_prefix(cur).unwrap_or(0);
    for _ in 0..n {
        cur.bump();
    }
    let mut delim = String::new();
    while let Some(c) = cur.peek(0) {
        if c == '(' || c == '\n' || delim.len() > 16 {
            break;
        }
        delim.push(c);
        cur.bump();
    }
    cur.bump();
    let close = format!("){delim}\"");
    let mut s = String::new();
    while cur.peek(0).is_some() {
        if cur.starts_with(&close) {
            for _ in 0..close.chars().count() {
                cur.bump();
            }
            return s;
        }
        if let Some(c) = cur.bump() {
            s.push(c);
        }
    }
    s
}

/// A character literal `'x'` / `'\n'` / `'A'`: consumed when it closes within the line.
fn char_literal(cur: &mut Cursor) -> bool {
    let len = if cur.peek(1) == Some('\\') {
        let mut i = 2;
        while i < 12 {
            match cur.peek(i + 1) {
                Some('\'') => break,
                Some('\n') | None => return false,
                _ => i += 1,
            }
        }
        if cur.peek(i + 1) != Some('\'') {
            return false;
        }
        i + 2
    } else if cur.peek(1).is_some_and(|c| c != '\n' && c != '\'') && cur.peek(2) == Some('\'') {
        3
    } else {
        return false;
    };
    for _ in 0..len {
        cur.bump();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idents(text: &str, f: Flavor) -> Vec<String> {
        tokenize(text, f).into_iter().filter_map(|t| t.ident().map(str::to_string)).collect()
    }

    #[test]
    fn comments_and_strings_are_skipped() {
        let t = "a // b\n/* c /* d */ e */ f \"g { h\" 'i' `j k`";
        assert_eq!(idents(t, Flavor::Kotlin), ["a", "f", "j k"]);
        assert_eq!(idents(t, Flavor::Java), ["a", "e", "f", "j k"]);
        assert_eq!(idents(t, Flavor::Go), ["a", "e", "f"]);
        let toks = tokenize("x \"a\\\"b\" y", Flavor::Go);
        assert_eq!(toks.get(1).map(|t| t.tok.clone()), Some(Tok::Str("a\"b".into())));
    }

    #[test]
    fn lines_are_tracked() {
        let toks = tokenize("a\n\"\"\"x\ny\"\"\" b\n'\\n'\n\n c", Flavor::Kotlin);
        let lines: Vec<(String, u32)> =
            toks.iter().filter_map(|t| t.ident().map(|i| (i.to_string(), t.line))).collect();
        assert_eq!(lines, [("a".into(), 0), ("b".into(), 2), ("c".into(), 5)].map(|(a, b): (String, u32)| (a, b)));
        let go = tokenize("x := `a\nb` + y", Flavor::Go);
        assert_eq!(go.last().map(|t| t.line), Some(1));
    }

    #[test]
    fn cpp_preprocessor_and_raw_strings() {
        let t = "#define TEST(a, b) \\\n  foo\nTEST(A, B) R\"x(})x\" { }";
        assert_eq!(idents(t, Flavor::Cpp), ["TEST", "A", "B"]);
    }

    #[test]
    fn unterminated_constructs_end_quietly() {
        for t in ["\"abc", "/* x", "'", "`x", "R\"(abc", "\"\"\"abc"] {
            for f in [Flavor::Java, Flavor::Kotlin, Flavor::Go, Flavor::Cpp, Flavor::Scala] {
                let _ = tokenize(t, f);
            }
        }
    }
}
