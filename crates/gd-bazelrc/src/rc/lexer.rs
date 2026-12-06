//! Port of hirschgarten's `Bazelrc.flex` (`intellij.bazel.languages/.../bazelrc/lexer/Bazelrc.flex`).
//!
//! JFlex semantics are reproduced by hand: in every state the longest match wins and ties go to the rule listed first
//! (rules shared by several states come after the state's own block). `[^] { yybegin(X); yypushback(1); }` rules switch
//! state without producing a token. All special characters are ASCII, so the lexer works on bytes and only the
//! one-character fallback has to step over whole UTF-8 characters.

use gd_core::TextRange;

use crate::psi::Token;

/// `BazelrcTokenTypes` plus IntelliJ's `WHITE_SPACE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tk {
    Ws,
    Comment,
    Import,
    DoubleQuote,
    SingleQuote,
    Command,
    Colon,
    Config,
    Flag,
    Eq,
    Value,
}

impl Tk {
    /// Whitespace and comments are hidden from the parser.
    pub fn is_trivia(self) -> bool {
        matches!(self, Tk::Ws | Tk::Comment)
    }

    /// The hirschgarten debug name (`Bazelrc:<name>`).
    pub fn debug_name(self) -> &'static str {
        match self {
            Tk::Ws => "WHITE_SPACE",
            Tk::Comment => "COMMENT",
            Tk::Import => "IMPORT",
            Tk::DoubleQuote => "\"",
            Tk::SingleQuote => "'",
            Tk::Command => "COMMAND",
            Tk::Colon => ":",
            Tk::Config => "CONFIG",
            Tk::Flag => "FLAG",
            Tk::Eq => "=",
            Tk::Value => "VALUE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    Initial,
    Import,
    Cmd,
    Config,
    CmdDq,
    ConfigDq,
    CmdSq,
    ConfigSq,
    Flags,
    Value,
    FlagDq,
    ValueDq,
    FlagSq,
    ValueSq,
}

struct Lx<'a> {
    s: &'a [u8],
}

const SQ: u8 = b'\'';
const DQ: u8 = b'"';

fn is_nl(c: u8) -> bool {
    c == b'\r' || c == b'\n'
}

fn is_space(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

impl Lx<'_> {
    fn at(&self, i: usize) -> Option<u8> {
        self.s.get(i).copied()
    }

    /// `SOFT_NL = \\\r?\n`: its length at `i`.
    fn soft_nl(&self, i: usize) -> Option<usize> {
        if self.at(i) != Some(b'\\') {
            return None;
        }
        match (self.at(i + 1), self.at(i + 2)) {
            (Some(b'\n'), _) => Some(2),
            (Some(b'\r'), Some(b'\n')) => Some(3),
            _ => None,
        }
    }

    /// Length of a run of units; `unit(i)` returns the length of one unit at `i` (0 = no match).
    fn run(&self, i: usize, unit: impl Fn(&Self, usize) -> usize) -> usize {
        let mut j = i;
        loop {
            let n = unit(self, j);
            if n == 0 {
                return j - i;
            }
            j += n;
        }
    }

    /// `{SOFT_NL} | [^<excluded>]` — one unit (the soft newline is the longer alternative).
    fn soft_or_not(&self, i: usize, excluded: &[u8]) -> usize {
        if let Some(n) = self.soft_nl(i) {
            return n;
        }
        match self.at(i) {
            Some(c) if !excluded.contains(&c) => 1,
            _ => 0,
        }
    }

    /// `{SOFT_NL} | \\<q> | [^<excluded>]`.
    fn soft_esc_or_not(&self, i: usize, q: u8, excluded: &[u8]) -> usize {
        if let Some(n) = self.soft_nl(i) {
            return n;
        }
        if self.at(i) == Some(b'\\') && self.at(i + 1) == Some(q) {
            return 2;
        }
        match self.at(i) {
            Some(c) if !excluded.contains(&c) => 1,
            _ => 0,
        }
    }

    /// `COMMENT = #({SOFT_NL} | [^\r\n])*` (and `{COMMENT}+`, which is the same).
    fn comment(&self, i: usize) -> usize {
        if self.at(i) != Some(b'#') {
            return 0;
        }
        1 + self.run(i + 1, |l, j| l.soft_or_not(j, b"\r\n"))
    }

    /// `({SOFT_NL} | {SPACE})+`
    fn soft_space(&self, i: usize) -> usize {
        self.run(i, |l, j| {
            if let Some(n) = l.soft_nl(j) {
                n
            } else if l.at(j).is_some_and(is_space) {
                1
            } else {
                0
            }
        })
    }

    /// `{SPACE}* {NL}+ [{SPACE}{NL}]*`
    fn space_nl(&self, i: usize) -> usize {
        let mut j = i;
        while self.at(j).is_some_and(is_space) {
            j += 1;
        }
        let nl_start = j;
        while self.at(j).is_some_and(is_nl) {
            j += 1;
        }
        if j == nl_start {
            return 0;
        }
        while self.at(j).is_some_and(|c| is_space(c) || is_nl(c)) {
            j += 1;
        }
        j - i
    }

    /// `{NL}+[{SPACE}{NL}]*`
    fn nl_space(&self, i: usize) -> usize {
        if !self.at(i).is_some_and(is_nl) {
            return 0;
        }
        self.space_nl(i)
    }

    /// `COMMAND = {SOFT_NL} | [^{COLON}{SQ}{DQ}{SPACE}{NL}]` — one unit.
    fn command_unit(&self, i: usize) -> usize {
        self.soft_or_not(i, b":'\" \t\r\n")
    }

    /// `(\\<q> | [{SPACE}<other quote>] | {COMMAND})+` inside quoted commands/configs.
    fn quoted_command(&self, i: usize, q: u8) -> usize {
        let other = if q == DQ { SQ } else { DQ };
        self.run(i, |l, j| {
            if l.at(j) == Some(b'\\') && l.at(j + 1) == Some(q) {
                return 2;
            }
            if l.at(j).is_some_and(|c| is_space(c) || c == other) {
                return 1;
            }
            l.command_unit(j)
        })
    }

    /// `NEG_TARGET = -\/{1,2}({SOFT_NL}|[^{SQ}{DQ}{SPACE}{NL}])+`
    fn neg_target(&self, i: usize) -> usize {
        if self.at(i) != Some(b'-') || self.at(i + 1) != Some(b'/') {
            return 0;
        }
        // `-/` followed by the body; a second slash is itself a body character, so this is the longest match.
        let body = self.run(i + 2, |l, j| l.soft_or_not(j, b"'\" \t\r\n"));
        if body == 0 { 0 } else { 2 + body }
    }

    /// `"-" (<unit>)+` for flag names.
    fn flag(&self, i: usize, unit: impl Fn(&Self, usize) -> usize) -> usize {
        if self.at(i) != Some(b'-') {
            return 0;
        }
        let n = self.run(i + 1, unit);
        if n == 0 { 0 } else { 1 + n }
    }

    /// `{Q} (SOFT_NL | \\Q | [^Q\r\n])* {Q}?` — quoted import path.
    fn quoted_value(&self, i: usize, q: u8) -> usize {
        if self.at(i) != Some(q) {
            return 0;
        }
        let mut n = 1 + self.run(i + 1, |l, j| l.soft_esc_or_not(j, q, &[q, b'\r', b'\n']));
        if self.at(i + n) == Some(q) {
            n += 1;
        }
        n
    }

    /// Byte length of the character at `i` (for the one-character fallback).
    fn char_len(&self, i: usize) -> usize {
        match self.at(i) {
            Some(c) if c < 0x80 => 1,
            Some(c) if c >= 0xF0 => 4,
            Some(c) if c >= 0xE0 => 3,
            Some(c) if c >= 0xC0 => 2,
            Some(_) => 1,
            None => 0,
        }
    }
}

/// Picks the longest of `(len, token, next state)` candidates; ties go to the earliest. `None` tokens are pushbacks.
fn best(cands: &[(usize, Option<Tk>, St)]) -> Option<(usize, Option<Tk>, St)> {
    let mut out: Option<(usize, Option<Tk>, St)> = None;
    for &c in cands {
        if c.0 == 0 {
            continue;
        }
        if out.is_none_or(|o| c.0 > o.0) {
            out = Some(c);
        }
    }
    out
}

/// One lexing step: `(length, token or pushback, next state)`; `None` when nothing matches.
fn step(l: &Lx<'_>, i: usize, st: St) -> Option<(usize, Option<Tk>, St)> {
    let c = l.at(i)?;
    let one = |pred: bool| usize::from(pred);
    // `[^]` with pushback: length 1 for tie-breaking, but consumes nothing.
    let pushback = 1;
    match st {
        St::Initial => {
            let ws = l.run(i, |l, j| {
                if let Some(n) = l.soft_nl(j) {
                    n
                } else {
                    usize::from(l.at(j).is_some_and(|c| is_space(c) || is_nl(c)))
                }
            });
            let kw = if l.s.get(i..).is_some_and(|r| r.starts_with(b"try-import")) {
                10
            } else if l.s.get(i..).is_some_and(|r| r.starts_with(b"import")) {
                6
            } else {
                0
            };
            best(&[
                (ws, Some(Tk::Ws), St::Initial),
                (l.comment(i), Some(Tk::Comment), St::Initial),
                (kw, Some(Tk::Import), St::Import),
                (pushback, None, St::Cmd),
            ])
        }
        St::Import => best(&[
            (l.soft_space(i), Some(Tk::Ws), St::Import),
            (
                l.soft_nl(i).unwrap_or(0).max(l.run(i, |l, j| match l.at(j) {
                    Some(c) if !b"'\" \t\r\n".contains(&c) => 1,
                    _ => 0,
                })),
                Some(Tk::Value),
                St::Import,
            ),
            (l.quoted_value(i, SQ), Some(Tk::Value), St::Import),
            (l.quoted_value(i, DQ), Some(Tk::Value), St::Import),
            (pushback, None, St::Initial),
        ]),
        St::Cmd => best(&[
            (one(c == SQ), Some(Tk::SingleQuote), St::CmdSq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::CmdDq),
            (one(c == b':'), Some(Tk::Colon), St::Config),
            (l.run(i, Lx::command_unit), Some(Tk::Command), St::Cmd),
            (l.run(i, |l, j| usize::from(l.at(j).is_some_and(is_space))), Some(Tk::Ws), St::Flags),
            (pushback, None, St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
        ]),
        St::Config => best(&[
            (one(c == b':'), Some(Tk::Colon), St::Config),
            (one(c == SQ), Some(Tk::SingleQuote), St::ConfigSq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::ConfigDq),
            (l.run(i, |l, j| l.soft_or_not(j, b"'\" \t\r\n")), Some(Tk::Config), St::Flags),
            (pushback, None, St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
        ]),
        St::CmdDq => best(&[
            (l.quoted_command(i, DQ), Some(Tk::Command), St::CmdDq),
            (one(c == b':'), Some(Tk::Colon), St::ConfigDq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
            (pushback, None, St::Flags),
        ]),
        St::ConfigDq => best(&[
            (l.quoted_command(i, DQ), Some(Tk::Config), St::ConfigDq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
            (pushback, None, St::Flags),
        ]),
        St::ConfigSq => best(&[
            (l.quoted_command(i, SQ), Some(Tk::Config), St::ConfigSq),
            (one(c == SQ), Some(Tk::SingleQuote), St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
            (pushback, None, St::Flags),
        ]),
        St::CmdSq => best(&[
            (l.quoted_command(i, SQ), Some(Tk::Command), St::CmdSq),
            (one(c == b':'), Some(Tk::Colon), St::ConfigSq),
            (one(c == SQ), Some(Tk::SingleQuote), St::Flags),
            (l.nl_space(i), Some(Tk::Ws), St::Initial),
            (pushback, None, St::Flags),
        ]),
        St::Flags => best(&[
            (l.neg_target(i), Some(Tk::Value), St::Flags),
            (l.flag(i, |l, j| l.soft_or_not(j, b"='\" \t\r\n")), Some(Tk::Flag), St::Flags),
            (one(c == b'='), Some(Tk::Eq), St::Value),
            (one(c == DQ), Some(Tk::DoubleQuote), St::FlagDq),
            (one(c == SQ), Some(Tk::SingleQuote), St::FlagSq),
            (l.soft_space(i), Some(Tk::Ws), St::Flags),
            (l.comment(i), Some(Tk::Comment), St::Initial),
            (l.space_nl(i), Some(Tk::Ws), St::Initial),
            (pushback, None, St::Value),
        ]),
        St::Value => best(&[
            (one(c == DQ), Some(Tk::DoubleQuote), St::ValueDq),
            (one(c == SQ), Some(Tk::SingleQuote), St::ValueSq),
            (l.run(i, |l, j| l.soft_or_not(j, b"\"' \t\r\n")), Some(Tk::Value), St::Value),
            (l.soft_space(i), Some(Tk::Ws), St::Flags),
            (l.comment(i), Some(Tk::Comment), St::Initial),
            (l.space_nl(i), Some(Tk::Ws), St::Initial),
        ]),
        St::FlagDq => best(&[
            (l.neg_target(i), Some(Tk::Value), St::FlagDq),
            (l.flag(i, |l, j| l.soft_esc_or_not(j, DQ, b"=\"\r\n")), Some(Tk::Flag), St::FlagDq),
            (one(c == b'='), Some(Tk::Eq), St::ValueDq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::Flags),
            (pushback, None, St::Flags),
        ]),
        St::ValueDq => best(&[
            (l.run(i, |l, j| l.soft_esc_or_not(j, DQ, b"\"\r\n")), Some(Tk::Value), St::ValueDq),
            (one(c == DQ), Some(Tk::DoubleQuote), St::Flags),
            (pushback, None, St::Flags),
        ]),
        St::FlagSq => best(&[
            (l.neg_target(i), Some(Tk::Value), St::FlagSq),
            (l.flag(i, |l, j| l.soft_esc_or_not(j, SQ, b"='\r\n")), Some(Tk::Flag), St::FlagSq),
            (one(c == b'='), Some(Tk::Eq), St::ValueSq),
            (one(c == SQ), Some(Tk::SingleQuote), St::Flags),
            (pushback, None, St::Flags),
        ]),
        St::ValueSq => best(&[
            (l.run(i, |l, j| l.soft_esc_or_not(j, SQ, b"'\r\n")), Some(Tk::Value), St::ValueSq),
            (one(c == SQ), Some(Tk::SingleQuote), St::Flags),
            (pushback, None, St::Flags),
        ]),
    }
}

/// Tokenizes a whole `.bazelrc` file. Every byte belongs to exactly one token.
pub fn tokenize(text: &str) -> Vec<Token<Tk>> {
    let l = Lx { s: text.as_bytes() };
    let mut out: Vec<Token<Tk>> = Vec::new();
    let mut st = St::Initial;
    let mut i = 0usize;
    let mut pushbacks = 0u32;
    while i < l.s.len() {
        let next = step(&l, i, st);
        match next {
            Some((_, None, next_state)) if pushbacks < 16 => {
                st = next_state;
                pushbacks += 1;
            }
            Some((len, Some(tk), next_state)) => {
                let len = len.min(l.s.len() - i);
                push(&mut out, tk, i, i + len);
                i += len;
                st = next_state;
                pushbacks = 0;
            }
            _ => {
                // JFlex would report an error; keep going with a one-character VALUE (never seen in practice).
                let len = l.char_len(i).max(1).min(l.s.len() - i);
                push(&mut out, Tk::Value, i, i + len);
                i += len;
                st = St::Initial;
                pushbacks = 0;
            }
        }
    }
    out
}

fn push(out: &mut Vec<Token<Tk>>, kind: Tk, start: usize, end: usize) {
    let to32 = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    out.push(Token { kind, range: TextRange::new(to32(start), to32(end)) });
}

#[cfg(test)]
#[allow(clippy::string_slice)]
mod tests {
    use super::*;

    fn lex(text: &str) -> Vec<(Tk, &str)> {
        tokenize(text).iter().map(|t| (t.kind, &text[t.range.start as usize..t.range.end as usize])).collect()
    }

    #[test]
    fn basic_line() {
        assert_eq!(
            lex("build:opt --foo=bar -c opt"),
            vec![
                (Tk::Command, "build"),
                (Tk::Colon, ":"),
                (Tk::Config, "opt"),
                (Tk::Ws, " "),
                (Tk::Flag, "--foo"),
                (Tk::Eq, "="),
                (Tk::Value, "bar"),
                (Tk::Ws, " "),
                (Tk::Flag, "-c"),
                (Tk::Ws, " "),
                (Tk::Value, "opt"),
            ]
        );
    }

    #[test]
    fn negative_targets_and_double_dash() {
        assert_eq!(
            lex("build -- -//src:x //..."),
            vec![
                (Tk::Command, "build"),
                (Tk::Ws, " "),
                (Tk::Flag, "--"),
                (Tk::Ws, " "),
                (Tk::Value, "-//src:x"),
                (Tk::Ws, " "),
                (Tk::Value, "//..."),
            ]
        );
        assert_eq!(lex("b -/x")[2], (Tk::Value, "-/x"));
    }

    #[test]
    fn import_keywords_and_comments() {
        assert_eq!(
            lex("try-import %workspace%/a.rc # c\n# x \\\ncontinued\nimport \"q w\""),
            vec![
                (Tk::Import, "try-import"),
                (Tk::Ws, " "),
                (Tk::Value, "%workspace%/a.rc"),
                (Tk::Ws, " "),
                (Tk::Value, "#"),
                (Tk::Ws, " "),
                (Tk::Value, "c"),
                (Tk::Ws, "\n"),
                (Tk::Comment, "# x \\\ncontinued"),
                (Tk::Ws, "\n"),
                (Tk::Import, "import"),
                (Tk::Ws, " "),
                (Tk::Value, "\"q w\""),
            ]
        );
    }

    #[test]
    fn every_byte_is_covered() {
        for text in ["", "\"", "'build:\"x", "build \"--a=b\" '--c' \\\r\n --d", "ü --ä=ö\n-", "build\r\n--x"] {
            let toks = tokenize(text);
            let mut pos = 0;
            for t in &toks {
                assert_eq!(t.range.start as usize, pos, "{text:?}: {toks:?}");
                assert!(t.range.end > t.range.start);
                pos = t.range.end as usize;
            }
            assert_eq!(pos, text.len());
        }
    }
}
