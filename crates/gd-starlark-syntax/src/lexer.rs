//! Lossless physical lexer and the logical (indent-aware) token stream.
//!
//! The physical lexer is a port of HG `lexer/Starlark.flex` (JFlex, longest match), the logical stream a port of
//! HG `lexer/StarlarkIndentingLexer.kt` + `IndentStack.kt`. Deviation: `\r\n` is one [`TokenKind::Newline`] and a
//! lone `\r` is whitespace (IntelliJ normalises line separators before lexing; OpenIDEA does not).

use gd_core::TextRange;

/// Token kinds of the physical (lossless) and logical streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// A name (also the soft keyword `type`).
    Ident,
    /// Integer literal (`0`, `12`, `0x1F`, `0o17`).
    Int,
    /// Float literal (`1.`, `1.5e3`, `.5`).
    Float,
    /// String literal, optionally `r`-prefixed, possibly unterminated.
    String,
    /// Bytes literal (`b`, `br`, `rb` prefix), possibly unterminated.
    Bytes,
    /// `# …` up to the line end.
    Comment,
    /// A Starlark keyword.
    Keyword(Kw),
    /// A Python keyword that Starlark reserves (`class`, `while`, …).
    ReservedKeyword(Kw),
    /// An operator.
    Op(Op),
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `,`
    Comma,
    /// `:`
    Colon,
    /// `;`
    Semicolon,
    /// `.`
    Dot,
    /// `->`
    Arrow,
    /// `...`
    Ellipsis,
    /// A backslash followed by a line break.
    LineContinuation,
    /// `\n` or `\r\n`.
    Newline,
    /// A run of spaces, tabs and lone `\r`.
    Whitespace,
    /// Any other character (one per token).
    BadChar,
    // synthetic (logical stream only):
    /// A line opens a block (zero length, at the first token of the line).
    Indent,
    /// A line closes a block (zero length).
    Dedent,
    /// The indent of a line matches no outer level (zero length, before the last dedent).
    InconsistentDedent,
    /// End of a logical line (zero length, at the end of the line's last token or comment).
    StatementBreak,
    /// End of text (zero length).
    Eof,
}

/// Keywords; the ones after `False` are reserved (lexed as [`TokenKind::ReservedKeyword`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kw {
    /// `and`
    And,
    /// `break`
    Break,
    /// `continue`
    Continue,
    /// `def`
    Def,
    /// `elif`
    Elif,
    /// `else`
    Else,
    /// `for`
    For,
    /// `if`
    If,
    /// `in`
    In,
    /// `lambda`
    Lambda,
    /// `load`
    Load,
    /// `not`
    Not,
    /// `or`
    Or,
    /// `pass`
    Pass,
    /// `return`
    Return,
    /// `None`
    None,
    /// `True`
    True,
    /// `False`
    False,
    // reserved:
    /// `as`
    As,
    /// `assert`
    Assert,
    /// `async`
    Async,
    /// `await`
    Await,
    /// `class`
    Class,
    /// `del`
    Del,
    /// `except`
    Except,
    /// `finally`
    Finally,
    /// `from`
    From,
    /// `global`
    Global,
    /// `import`
    Import,
    /// `is`
    Is,
    /// `nonlocal`
    Nonlocal,
    /// `raise`
    Raise,
    /// `try`
    Try,
    /// `while`
    While,
    /// `with`
    With,
    /// `yield`
    Yield,
}

impl Kw {
    /// The keyword's source text.
    pub fn as_str(self) -> &'static str {
        match self {
            Kw::And => "and",
            Kw::Break => "break",
            Kw::Continue => "continue",
            Kw::Def => "def",
            Kw::Elif => "elif",
            Kw::Else => "else",
            Kw::For => "for",
            Kw::If => "if",
            Kw::In => "in",
            Kw::Lambda => "lambda",
            Kw::Load => "load",
            Kw::Not => "not",
            Kw::Or => "or",
            Kw::Pass => "pass",
            Kw::Return => "return",
            Kw::None => "None",
            Kw::True => "True",
            Kw::False => "False",
            Kw::As => "as",
            Kw::Assert => "assert",
            Kw::Async => "async",
            Kw::Await => "await",
            Kw::Class => "class",
            Kw::Del => "del",
            Kw::Except => "except",
            Kw::Finally => "finally",
            Kw::From => "from",
            Kw::Global => "global",
            Kw::Import => "import",
            Kw::Is => "is",
            Kw::Nonlocal => "nonlocal",
            Kw::Raise => "raise",
            Kw::Try => "try",
            Kw::While => "while",
            Kw::With => "with",
            Kw::Yield => "yield",
        }
    }

    /// Whether Starlark reserves this Python keyword (it is not a Starlark keyword).
    pub fn is_reserved(self) -> bool {
        !matches!(
            self,
            Kw::And
                | Kw::Break
                | Kw::Continue
                | Kw::Def
                | Kw::Elif
                | Kw::Else
                | Kw::For
                | Kw::If
                | Kw::In
                | Kw::Lambda
                | Kw::Load
                | Kw::Not
                | Kw::Or
                | Kw::Pass
                | Kw::Return
                | Kw::None
                | Kw::True
                | Kw::False
        )
    }

    /// The keyword spelled `s`, if any (case-sensitive).
    pub fn from_word(s: &str) -> Option<Kw> {
        Some(match s {
            "and" => Kw::And,
            "break" => Kw::Break,
            "continue" => Kw::Continue,
            "def" => Kw::Def,
            "elif" => Kw::Elif,
            "else" => Kw::Else,
            "for" => Kw::For,
            "if" => Kw::If,
            "in" => Kw::In,
            "lambda" => Kw::Lambda,
            "load" => Kw::Load,
            "not" => Kw::Not,
            "or" => Kw::Or,
            "pass" => Kw::Pass,
            "return" => Kw::Return,
            "None" => Kw::None,
            "True" => Kw::True,
            "False" => Kw::False,
            "as" => Kw::As,
            "assert" => Kw::Assert,
            "async" => Kw::Async,
            "await" => Kw::Await,
            "class" => Kw::Class,
            "del" => Kw::Del,
            "except" => Kw::Except,
            "finally" => Kw::Finally,
            "from" => Kw::From,
            "global" => Kw::Global,
            "import" => Kw::Import,
            "is" => Kw::Is,
            "nonlocal" => Kw::Nonlocal,
            "raise" => Kw::Raise,
            "try" => Kw::Try,
            "while" => Kw::While,
            "with" => Kw::With,
            "yield" => Kw::Yield,
            _ => return None,
        })
    }
}

/// Operators (punctuation that is not a bracket, separator, `->` or `...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `**`
    StarStar,
    /// `/`
    Slash,
    /// `//`
    SlashSlash,
    /// `%`
    Percent,
    /// `~`
    Tilde,
    /// `&`
    Amp,
    /// `|`
    Pipe,
    /// `^`
    Caret,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `=`
    Assign,
    /// `==`
    EqEq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `>`
    Gt,
    /// `<=`
    Le,
    /// `>=`
    Ge,
    /// `+=`
    PlusEq,
    /// `-=`
    MinusEq,
    /// `*=`
    StarEq,
    /// `/=`
    SlashEq,
    /// `//=`
    SlashSlashEq,
    /// `%=`
    PercentEq,
    /// `&=`
    AmpEq,
    /// `|=`
    PipeEq,
    /// `^=`
    CaretEq,
    /// `<<=`
    ShlEq,
    /// `>>=`
    ShrEq,
}

impl Op {
    /// The operator's source text.
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Plus => "+",
            Op::Minus => "-",
            Op::Star => "*",
            Op::StarStar => "**",
            Op::Slash => "/",
            Op::SlashSlash => "//",
            Op::Percent => "%",
            Op::Tilde => "~",
            Op::Amp => "&",
            Op::Pipe => "|",
            Op::Caret => "^",
            Op::Shl => "<<",
            Op::Shr => ">>",
            Op::Assign => "=",
            Op::EqEq => "==",
            Op::NotEq => "!=",
            Op::Lt => "<",
            Op::Gt => ">",
            Op::Le => "<=",
            Op::Ge => ">=",
            Op::PlusEq => "+=",
            Op::MinusEq => "-=",
            Op::StarEq => "*=",
            Op::SlashEq => "/=",
            Op::SlashSlashEq => "//=",
            Op::PercentEq => "%=",
            Op::AmpEq => "&=",
            Op::PipeEq => "|=",
            Op::CaretEq => "^=",
            Op::ShlEq => "<<=",
            Op::ShrEq => ">>=",
        }
    }

    /// Whether this is an augmented assignment operator (`+=` … `>>=`).
    pub fn is_aug_assign(self) -> bool {
        matches!(
            self,
            Op::PlusEq
                | Op::MinusEq
                | Op::StarEq
                | Op::SlashEq
                | Op::SlashSlashEq
                | Op::PercentEq
                | Op::AmpEq
                | Op::PipeEq
                | Op::CaretEq
                | Op::ShlEq
                | Op::ShrEq
        )
    }
}

impl TokenKind {
    /// Whitespace, newlines, line continuations and comments.
    pub fn is_trivia(self) -> bool {
        matches!(self, TokenKind::Whitespace | TokenKind::Newline | TokenKind::LineContinuation | TokenKind::Comment)
    }

    /// The zero-length tokens of the logical stream.
    pub fn is_synthetic(self) -> bool {
        matches!(
            self,
            TokenKind::Indent
                | TokenKind::Dedent
                | TokenKind::InconsistentDedent
                | TokenKind::StatementBreak
                | TokenKind::Eof
        )
    }

    /// `(`, `[` or `{`.
    pub fn is_open_bracket(self) -> bool {
        matches!(self, TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace)
    }

    /// `)`, `]` or `}`.
    pub fn is_close_bracket(self) -> bool {
        matches!(self, TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace)
    }

    /// The HG debug name of the token type (used in parser messages: "Statement expected, found …").
    pub fn debug_name(self) -> &'static str {
        match self {
            TokenKind::Ident => "identifier",
            TokenKind::Int => "integer",
            TokenKind::Float => "float",
            TokenKind::String => "string",
            TokenKind::Bytes => "bytes",
            TokenKind::Comment => "comment",
            TokenKind::Keyword(k) | TokenKind::ReservedKeyword(k) => k.as_str(),
            TokenKind::Op(o) => o.as_str(),
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::Comma => ",",
            TokenKind::Colon => ":",
            TokenKind::Semicolon => ";",
            TokenKind::Dot => ".",
            TokenKind::Arrow => "->",
            TokenKind::Ellipsis => "...",
            TokenKind::LineContinuation => "LINE_CONTINUATION",
            TokenKind::Newline => "LINE_BREAK",
            TokenKind::Whitespace => "SPACE",
            TokenKind::BadChar => "BAD_CHARACTER",
            TokenKind::Indent => "indent",
            TokenKind::Dedent => "dedent",
            TokenKind::InconsistentDedent => "inconsistent dedent",
            TokenKind::StatementBreak => "end of statement",
            TokenKind::Eof => "end of file",
        }
    }
}

/// A token and its byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token {
    /// Kind.
    pub kind: TokenKind,
    /// UTF-8 byte range (empty for synthetic tokens).
    pub range: TextRange,
}

/// Decoded shape of a string/bytes literal token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StringInfo {
    /// `r` prefix: backslashes are not escapes.
    pub raw: bool,
    /// `b` prefix.
    pub bytes: bool,
    /// Triple-quoted.
    pub triple: bool,
    /// `'` or `"`.
    pub quote: char,
    /// The closing quote(s) are present.
    pub terminated: bool,
    /// Range between the quotes.
    pub content: TextRange,
}

// ---------------------------------------------------------------------------------------------------------------------
// Physical lexer
// ---------------------------------------------------------------------------------------------------------------------

#[inline]
fn at(b: &[u8], i: usize) -> u8 {
    b.get(i).copied().unwrap_or(0)
}

fn is_ident_start_ascii(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident_continue_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_ident_start_char(c: char) -> bool {
    (c.is_alphabetic() || c == '_') && !c.is_numeric()
}

/// Scans a string body starting at the opening quote `q`; returns `(end, terminated)`. Port of the JFlex string
/// rules: a single-quoted string stops before a line break; a backslash escapes any following character; a
/// backslash at the very end is not part of the token.
pub(crate) fn scan_string(b: &[u8], q: usize) -> (usize, bool) {
    let quote = at(b, q);
    let len = b.len();
    if at(b, q + 1) == quote && at(b, q + 2) == quote {
        // Triple-quoted.
        let mut j = q + 3;
        loop {
            if j >= len {
                return (len, false);
            }
            let c = at(b, j);
            if c == b'\\' {
                if j + 1 < len {
                    j += 2;
                    continue;
                }
                return (j, false);
            }
            if c == quote {
                if at(b, j + 1) == quote && at(b, j + 2) == quote {
                    return (j + 3, true);
                }
                // One or two quotes that do not close: ONE_TWO_QUOTES.
                let n = if at(b, j + 1) == quote { 2 } else { 1 };
                let k = j + n;
                if k >= len {
                    return (j, false);
                }
                if at(b, k) == b'\\' {
                    if k + 1 < len {
                        j = k + 2;
                        continue;
                    }
                    return (j, false);
                }
                j = k + 1;
                continue;
            }
            j += 1;
        }
    }
    let mut j = q + 1;
    loop {
        if j >= len {
            return (len, false);
        }
        let c = at(b, j);
        if c == b'\\' {
            if j + 1 >= len {
                return (j, false);
            }
            if at(b, j + 1) == b'\r' && at(b, j + 2) == b'\n' {
                j += 3;
            } else {
                j += 2;
            }
            continue;
        }
        if c == b'\n' || (c == b'\r' && at(b, j + 1) == b'\n') {
            return (j, false);
        }
        if c == quote {
            return (j + 1, true);
        }
        j += 1;
    }
}

/// End of a number literal starting at `i` (a digit, or `.` followed by a digit) and its kind.
fn scan_number(b: &[u8], i: usize) -> (usize, TokenKind) {
    let digits = |mut j: usize, f: fn(u8) -> bool| {
        while f(at(b, j)) {
            j += 1;
        }
        j
    };
    let dec = |c: u8| c.is_ascii_digit();
    let exponent = |j: usize| -> Option<usize> {
        if matches!(at(b, j), b'e' | b'E') {
            let mut k = j + 1;
            if matches!(at(b, k), b'+' | b'-') {
                k += 1;
            }
            if dec(at(b, k)) {
                return Some(digits(k, dec));
            }
        }
        None
    };
    if at(b, i) == b'.' {
        let end = digits(i + 1, dec);
        return (exponent(end).unwrap_or(end), TokenKind::Float);
    }
    // INT candidates.
    let mut int_end = i + 1;
    if at(b, i) == b'0' {
        match at(b, i + 1) {
            b'x' | b'X' if at(b, i + 2).is_ascii_hexdigit() => int_end = digits(i + 2, |c| c.is_ascii_hexdigit()),
            b'o' | b'O' if matches!(at(b, i + 2), b'0'..=b'7') => int_end = digits(i + 2, |c| matches!(c, b'0'..=b'7')),
            _ => {}
        }
    } else {
        int_end = digits(i, dec);
    }
    // FLOAT candidates: DECIMALS '.' DECIMALS? EXPONENT? | DECIMALS EXPONENT.
    let ds = digits(i, dec);
    let mut float_end = 0usize;
    if at(b, ds) == b'.' {
        let after = digits(ds + 1, dec);
        float_end = exponent(after).unwrap_or(after);
    } else if let Some(e) = exponent(ds) {
        float_end = e;
    }
    if float_end > int_end { (float_end, TokenKind::Float) } else { (int_end, TokenKind::Int) }
}

fn scan_op(b: &[u8], i: usize) -> Option<(usize, TokenKind)> {
    let c0 = at(b, i);
    let c1 = at(b, i + 1);
    let c2 = at(b, i + 2);
    use TokenKind as T;
    let (n, k) = match c0 {
        b'+' if c1 == b'=' => (2, T::Op(Op::PlusEq)),
        b'+' => (1, T::Op(Op::Plus)),
        b'-' if c1 == b'=' => (2, T::Op(Op::MinusEq)),
        b'-' if c1 == b'>' => (2, T::Arrow),
        b'-' => (1, T::Op(Op::Minus)),
        b'*' if c1 == b'*' => (2, T::Op(Op::StarStar)),
        b'*' if c1 == b'=' => (2, T::Op(Op::StarEq)),
        b'*' => (1, T::Op(Op::Star)),
        b'/' if c1 == b'/' && c2 == b'=' => (3, T::Op(Op::SlashSlashEq)),
        b'/' if c1 == b'/' => (2, T::Op(Op::SlashSlash)),
        b'/' if c1 == b'=' => (2, T::Op(Op::SlashEq)),
        b'/' => (1, T::Op(Op::Slash)),
        b'%' if c1 == b'=' => (2, T::Op(Op::PercentEq)),
        b'%' => (1, T::Op(Op::Percent)),
        b'~' => (1, T::Op(Op::Tilde)),
        b'&' if c1 == b'=' => (2, T::Op(Op::AmpEq)),
        b'&' => (1, T::Op(Op::Amp)),
        b'|' if c1 == b'=' => (2, T::Op(Op::PipeEq)),
        b'|' => (1, T::Op(Op::Pipe)),
        b'^' if c1 == b'=' => (2, T::Op(Op::CaretEq)),
        b'^' => (1, T::Op(Op::Caret)),
        b'<' if c1 == b'<' && c2 == b'=' => (3, T::Op(Op::ShlEq)),
        b'<' if c1 == b'<' => (2, T::Op(Op::Shl)),
        b'<' if c1 == b'=' => (2, T::Op(Op::Le)),
        b'<' => (1, T::Op(Op::Lt)),
        b'>' if c1 == b'>' && c2 == b'=' => (3, T::Op(Op::ShrEq)),
        b'>' if c1 == b'>' => (2, T::Op(Op::Shr)),
        b'>' if c1 == b'=' => (2, T::Op(Op::Ge)),
        b'>' => (1, T::Op(Op::Gt)),
        b'=' if c1 == b'=' => (2, T::Op(Op::EqEq)),
        b'=' => (1, T::Op(Op::Assign)),
        b'!' if c1 == b'=' => (2, T::Op(Op::NotEq)),
        b'.' if c1 == b'.' && c2 == b'.' => (3, T::Ellipsis),
        b'.' => (1, T::Dot),
        b',' => (1, T::Comma),
        b';' => (1, T::Semicolon),
        b':' => (1, T::Colon),
        b'(' => (1, T::LParen),
        b')' => (1, T::RParen),
        b'[' => (1, T::LBracket),
        b']' => (1, T::RBracket),
        b'{' => (1, T::LBrace),
        b'}' => (1, T::RBrace),
        _ => return None,
    };
    Some((i + n, k))
}

/// Length in bytes of the UTF-8 character starting with byte `c` (1 for a stray continuation byte).
fn utf8_len(c: u8) -> usize {
    match c {
        0xF0..=0xFF => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

/// Physical tokens, lossless (ranges tile the text).
pub fn lex(text: &str) -> Vec<Token> {
    let b = text.as_bytes();
    let len = b.len();
    let mut out = Vec::with_capacity(len / 4 + 1);
    let mut i = 0usize;
    while i < len {
        let c = at(b, i);
        let (end, kind) = match c {
            b' ' | b'\t' | b'\r' if !(c == b'\r' && at(b, i + 1) == b'\n') => {
                let mut j = i + 1;
                while matches!(at(b, j), b' ' | b'\t') || (at(b, j) == b'\r' && at(b, j + 1) != b'\n' && j < len) {
                    j += 1;
                }
                (j, TokenKind::Whitespace)
            }
            b'\r' => (i + 2, TokenKind::Newline),
            b'\n' => (i + 1, TokenKind::Newline),
            b'\\' => match (at(b, i + 1), at(b, i + 2)) {
                (b'\n', _) => (i + 2, TokenKind::LineContinuation),
                (b'\r', b'\n') => (i + 3, TokenKind::LineContinuation),
                _ => (i + 1, TokenKind::BadChar),
            },
            b'#' => {
                let mut j = i + 1;
                while j < len && !matches!(at(b, j), b'\n' | b'\r') {
                    j += 1;
                }
                (j, TokenKind::Comment)
            }
            b'"' | b'\'' => (scan_string(b, i).0, TokenKind::String),
            b'0'..=b'9' => {
                let (e, k) = scan_number(b, i);
                (e, k)
            }
            b'.' if at(b, i + 1).is_ascii_digit() => scan_number(b, i),
            _ if is_ident_start_ascii(c) || c >= 0x80 => lex_word(text, b, i),
            _ => match scan_op(b, i) {
                Some((e, k)) => (e, k),
                None => (i + 1, TokenKind::BadChar),
            },
        };
        let end = end.clamp(i + 1, len);
        out.push(Token { kind, range: TextRange::new(i as u32, end as u32) });
        i = end;
    }
    out
}

/// An identifier, keyword, prefixed string/bytes literal, or a non-ASCII bad character at `i`.
fn lex_word(text: &str, b: &[u8], i: usize) -> (usize, TokenKind) {
    let c = at(b, i);
    let is_quote = |x: u8| x == b'"' || x == b'\'';
    // String prefixes (lowercase only, as in Starlark.flex).
    if c == b'r' || c == b'b' {
        let c1 = at(b, i + 1);
        if is_quote(c1) {
            let kind = if c == b'b' { TokenKind::Bytes } else { TokenKind::String };
            return (scan_string(b, i + 1).0, kind);
        }
        if ((c == b'b' && c1 == b'r') || (c == b'r' && c1 == b'b')) && is_quote(at(b, i + 2)) {
            return (scan_string(b, i + 2).0, TokenKind::Bytes);
        }
    }
    let Some(rest) = text.get(i..) else {
        return (i + 1, TokenKind::BadChar);
    };
    let mut chars = rest.char_indices();
    match chars.next() {
        Some((_, ch)) if is_ident_start_char(ch) => {}
        Some((_, ch)) => return (i + ch.len_utf8(), TokenKind::BadChar),
        None => return (i + utf8_len(c), TokenKind::BadChar),
    }
    let mut end = rest.len();
    for (off, ch) in chars {
        if !is_ident_continue_char(ch) {
            end = off;
            break;
        }
    }
    let word = rest.get(..end).unwrap_or("");
    let kind = match Kw::from_word(word) {
        Some(k) if k.is_reserved() => TokenKind::ReservedKeyword(k),
        Some(k) => TokenKind::Keyword(k),
        None => TokenKind::Ident,
    };
    (i + end, kind)
}

// ---------------------------------------------------------------------------------------------------------------------
// String helpers
// ---------------------------------------------------------------------------------------------------------------------

/// Prefix/quote/termination of a string or bytes token; `None` for other tokens.
pub fn string_info(text: &str, tok: &Token) -> Option<StringInfo> {
    if !matches!(tok.kind, TokenKind::String | TokenKind::Bytes) {
        return None;
    }
    let b = text.as_bytes();
    let start = tok.range.start as usize;
    let end = (tok.range.end as usize).min(b.len());
    let mut q = start;
    let mut raw = false;
    let mut bytes = false;
    while q < end && matches!(at(b, q), b'r' | b'b') {
        if at(b, q) == b'r' {
            raw = true;
        } else {
            bytes = true;
        }
        q += 1;
    }
    let quote = at(b, q);
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let triple = at(b, q + 1) == quote && at(b, q + 2) == quote && q + 3 <= end;
    let qlen = if triple { 3 } else { 1 };
    let (scan_end, closed) = scan_string(b, q);
    let terminated = closed && scan_end == end;
    let content_start = (q + qlen).min(end);
    let content_end = if terminated { end - qlen } else { end };
    Some(StringInfo {
        raw,
        bytes,
        triple,
        quote: char::from(quote),
        terminated,
        content: TextRange::new(content_start as u32, content_end.max(content_start) as u32),
    })
}

/// One escape sequence inside a non-raw string: its byte length and decoded value (`None` = keep verbatim).
pub(crate) fn escape_at(s: &str, i: usize) -> Option<(usize, Option<String>)> {
    let b = s.as_bytes();
    if at(b, i) != b'\\' || i + 1 >= b.len() {
        return None;
    }
    let c = at(b, i + 1);
    let simple = |ch: char| Some((2, Some(ch.to_string())));
    match c {
        b'\\' => simple('\\'),
        b'\'' => simple('\''),
        b'"' => simple('"'),
        b'n' => simple('\n'),
        b't' => simple('\t'),
        b'r' => simple('\r'),
        b'a' => simple('\u{7}'),
        b'b' => simple('\u{8}'),
        b'f' => simple('\u{c}'),
        b'v' => simple('\u{b}'),
        b'\n' => Some((2, Some(String::new()))),
        b'\r' if at(b, i + 2) == b'\n' => Some((3, Some(String::new()))),
        b'0'..=b'7' => {
            let mut n = 1;
            let mut v: u32 = u32::from(c - b'0');
            while n < 3 && matches!(at(b, i + 1 + n), b'0'..=b'7') {
                v = v * 8 + u32::from(at(b, i + 1 + n) - b'0');
                n += 1;
            }
            Some((1 + n, char::from_u32(v).map(|ch| ch.to_string())))
        }
        b'x' | b'u' | b'U' => {
            let want = match c {
                b'x' => 2,
                b'u' => 4,
                _ => 8,
            };
            let hex = s.get(i + 2..i + 2 + want)?;
            if !hex.bytes().all(|h| h.is_ascii_hexdigit()) {
                return Some((2, None));
            }
            let v = u32::from_str_radix(hex, 16).ok()?;
            Some((2 + want, char::from_u32(v).map(|ch| ch.to_string())))
        }
        _ => {
            // Unknown escape: kept verbatim (backslash and the character).
            let ch_len = s.get(i + 1..).and_then(|r| r.chars().next()).map_or(1, char::len_utf8);
            Some((1 + ch_len, None))
        }
    }
}

/// The value of a string literal (escape sequences decoded unless raw).
pub fn unescape(text: &str, info: &StringInfo) -> String {
    let Some(content) = text.get(info.content.as_usize()) else {
        return String::new();
    };
    if info.raw || !content.contains('\\') {
        return content.to_string();
    }
    let mut out = String::with_capacity(content.len());
    let mut i = 0usize;
    let mut last = 0usize;
    let b = content.as_bytes();
    while i < b.len() {
        if at(b, i) == b'\\' {
            match escape_at(content, i) {
                Some((n, value)) => {
                    out.push_str(content.get(last..i).unwrap_or(""));
                    match value {
                        Some(v) => out.push_str(&v),
                        None => out.push_str(content.get(i..i + n).unwrap_or("")),
                    }
                    i += n;
                    last = i;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    out.push_str(content.get(last..).unwrap_or(""));
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// Logical stream (HG StarlarkIndentingLexer + IndentStack)
// ---------------------------------------------------------------------------------------------------------------------

/// The logical stream plus, per token, whether a line break precedes it (HG `followsLineBreak`, also inside
/// brackets; the first token of the text counts as following a line break).
pub(crate) struct LogicalStream {
    pub tokens: Vec<Token>,
    pub nl_before: Vec<bool>,
}

/// HG `IndentStack`: indent levels from 0 up; levels opened by an inconsistent dedent give no dedent when closed.
struct IndentStack {
    levels: Vec<(u32, bool)>,
}

enum IndentChange {
    Indented,
    Dedented { closed: usize, inconsistent: bool },
}

impl IndentStack {
    fn top(&self) -> u32 {
        self.levels.last().map_or(0, |l| l.0)
    }

    fn change_to(&mut self, indent: u32) -> Option<IndentChange> {
        let top = self.top();
        if indent > top {
            self.levels.push((indent, false));
            return Some(IndentChange::Indented);
        }
        if indent == top {
            return None;
        }
        let mut closed = 0usize;
        while indent < self.top() && self.levels.len() > 1 {
            if let Some((_, inconsistent)) = self.levels.pop()
                && !inconsistent
            {
                closed += 1;
            }
        }
        let inconsistent = indent > self.top();
        if inconsistent {
            self.levels.push((indent, true));
        }
        if closed == 0 && !inconsistent { None } else { Some(IndentChange::Dedented { closed, inconsistent }) }
    }
}

struct LineBreak {
    start: u32,
    end: u32,
    next_indent: u32,
}

fn is_operand_start(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Ident
            | TokenKind::Int
            | TokenKind::Float
            | TokenKind::String
            | TokenKind::Bytes
            | TokenKind::Ellipsis
            | TokenKind::Keyword(Kw::None | Kw::True | Kw::False)
    )
}

fn is_expression_end(k: TokenKind) -> bool {
    is_operand_start(k) || k.is_close_bracket()
}

fn is_keyword_outside_brackets(k: TokenKind) -> bool {
    matches!(k, TokenKind::Keyword(Kw::Break | Kw::Continue | Kw::Def | Kw::Elif | Kw::Load | Kw::Pass | Kw::Return))
}

pub(crate) fn is_compound_keyword(k: TokenKind) -> bool {
    matches!(k, TokenKind::Keyword(Kw::Def | Kw::Elif | Kw::Else | Kw::For | Kw::If))
}

fn is_string_kind(k: TokenKind) -> bool {
    matches!(k, TokenKind::String | TokenKind::Bytes)
}

fn pairs_with(open: TokenKind, close: TokenKind) -> bool {
    matches!(
        (open, close),
        (TokenKind::LParen, TokenKind::RParen)
            | (TokenKind::LBracket, TokenKind::RBracket)
            | (TokenKind::LBrace, TokenKind::RBrace)
    )
}

struct Indenter<'a> {
    text: &'a str,
    phys: &'a [Token],
    p: usize,
    indents: IndentStack,
    /// Open brackets (kind, indent of the line where it opened), outermost first.
    brackets: Vec<(TokenKind, u32)>,
    line_indent: u32,
    first_sig: Option<TokenKind>,
    last_sig: Option<TokenKind>,
    saw_newline: bool,
    out: LogicalStream,
}

impl Indenter<'_> {
    fn kind(&self) -> Option<TokenKind> {
        self.phys.get(self.p).map(|t| t.kind)
    }

    fn pos(&self) -> u32 {
        self.phys.get(self.p).map_or(self.text.len() as u32, |t| t.range.start)
    }

    fn push(&mut self, kind: TokenKind, range: TextRange, nl: bool) {
        self.out.tokens.push(Token { kind, range });
        self.out.nl_before.push(nl);
    }

    fn push_marker(&mut self, kind: TokenKind, offset: u32) {
        self.push(kind, TextRange::empty(offset), false);
    }

    /// HG `readLineBreak`: whitespace, line breaks and continuations from the current token.
    fn read_line_break(&mut self, start: u32) -> LineBreak {
        let mut indent: u32 = 0;
        while let Some(tok) = self.phys.get(self.p).copied() {
            match tok.kind {
                TokenKind::Newline => {
                    self.saw_newline = true;
                    indent = 0;
                    self.p += 1;
                }
                TokenKind::Whitespace => {
                    let ws = self.text.get(tok.range.as_usize()).unwrap_or("");
                    for ch in ws.bytes() {
                        indent = match ch {
                            b'\t' => (indent / 8 + 1).saturating_mul(8),
                            b' ' => indent.saturating_add(1),
                            _ => indent,
                        };
                    }
                    self.p += 1;
                }
                TokenKind::LineContinuation => {
                    self.p += 1;
                    while self.kind() == Some(TokenKind::Whitespace) {
                        self.p += 1;
                    }
                }
                _ => break,
            }
        }
        LineBreak { start, end: self.pos(), next_indent: indent }
    }

    /// HG `processLineBreaks` + `trackLineBreaks`.
    fn process_run(&mut self, start: u32) {
        let mut last = self.read_line_break(start);
        let first_start = last.start;
        while let Some(tok) = self.phys.get(self.p).copied()
            && tok.kind == TokenKind::Comment
        {
            self.p += 1;
            last = self.read_line_break(tok.range.end);
        }
        let next = self.kind();
        self.line_indent = if next.is_none() { 0 } else { last.next_indent };
        if self.ends_brackets(next) {
            self.brackets.clear();
        }
        if !self.brackets.is_empty() {
            return;
        }
        if self.first_sig.is_some() {
            self.push_marker(TokenKind::StatementBreak, first_start);
        }
        self.first_sig = next;
        match self.indents.change_to(self.line_indent) {
            Some(IndentChange::Indented) => self.push_marker(TokenKind::Indent, last.end),
            Some(IndentChange::Dedented { closed, inconsistent }) => {
                if closed == 0 {
                    self.push_marker(TokenKind::InconsistentDedent, last.end);
                }
                for i in 0..closed {
                    if inconsistent && i + 1 == closed {
                        self.push_marker(TokenKind::InconsistentDedent, last.end);
                    }
                    self.push_marker(TokenKind::Dedent, last.end);
                }
            }
            None => {}
        }
    }

    /// HG `LexerState.endsBrackets`.
    fn ends_brackets(&self, next: Option<TokenKind>) -> bool {
        let Some(&(_, outer_indent)) = self.brackets.first() else {
            return false;
        };
        let Some(next) = next else {
            return true;
        };
        if is_keyword_outside_brackets(next) {
            return true;
        }
        let operand_after = is_operand_start(next)
            && self.last_sig.is_some_and(is_expression_end)
            && !(is_string_kind(next) && self.last_sig.is_some_and(is_string_kind));
        if !operand_after {
            return false;
        }
        self.line_indent <= outer_indent || self.first_sig.is_some_and(is_compound_keyword)
    }

    fn track_significant(&mut self, kind: TokenKind) {
        if kind.is_open_bracket() {
            self.brackets.push((kind, self.line_indent));
        } else if kind.is_close_bracket()
            && let Some(position) = self.brackets.iter().rposition(|(open, _)| pairs_with(*open, kind))
        {
            self.brackets.truncate(position);
        }
        self.last_sig = Some(kind);
    }

    fn run(mut self) -> LogicalStream {
        self.process_run(0);
        while let Some(tok) = self.phys.get(self.p).copied() {
            match tok.kind {
                TokenKind::Whitespace => {
                    let mut q = self.p;
                    while self.phys.get(q).is_some_and(|t| t.kind == TokenKind::Whitespace) {
                        q += 1;
                    }
                    match self.phys.get(q).map(|t| t.kind) {
                        None | Some(TokenKind::Newline) => self.process_run(tok.range.start),
                        _ => self.p = q,
                    }
                }
                TokenKind::Newline => self.process_run(tok.range.start),
                TokenKind::Comment | TokenKind::LineContinuation => {
                    self.p += 1;
                    if self.p >= self.phys.len() {
                        self.process_run(self.text.len() as u32);
                    }
                }
                kind => {
                    let nl = self.saw_newline;
                    self.saw_newline = false;
                    self.push(kind, tok.range, nl);
                    self.track_significant(kind);
                    self.p += 1;
                    if self.p >= self.phys.len() {
                        self.process_run(self.text.len() as u32);
                    }
                }
            }
        }
        let end = self.text.len() as u32;
        self.push(TokenKind::Eof, TextRange::empty(end), self.saw_newline);
        self.out
    }
}

pub(crate) fn logical_stream(text: &str, tokens: &[Token]) -> LogicalStream {
    Indenter {
        text,
        phys: tokens,
        p: 0,
        indents: IndentStack { levels: vec![(0, false)] },
        brackets: Vec::new(),
        line_indent: 0,
        first_sig: None,
        last_sig: None,
        saw_newline: true,
        out: LogicalStream { tokens: Vec::with_capacity(tokens.len() / 2 + 2), nl_before: Vec::new() },
    }
    .run()
}

/// Logical stream: physical tokens without trivia plus Indent/Dedent/StatementBreak and a final Eof, with HG
/// `StarlarkIndentingLexer` bracket recovery.
pub fn logical(text: &str, tokens: &[Token]) -> Vec<Token> {
    logical_stream(text, tokens).tokens
}
