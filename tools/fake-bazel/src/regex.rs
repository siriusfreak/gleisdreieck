//! A tiny regular-expression search for `kind(<pattern>, …)` and `filter(<pattern>, …)`: alternation `|` (top level),
//! `.`, `[…]`/`[^…]` (literals and ranges), `\` escapes, quantifiers `* + ?`, anchors `^ $`. Search semantics (match
//! anywhere), like Bazel's use of `java.util.regex.Matcher.find`. No groups: patterns with `(` are matched literally.

#[derive(Debug, Clone, PartialEq)]
enum Atom {
    Any,
    Lit(char),
    Class(Vec<(char, char)>, bool),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Rep {
    One,
    Star,
    Plus,
    Opt,
}

#[derive(Debug, Clone, PartialEq)]
struct Piece {
    atom: Atom,
    rep: Rep,
}

#[derive(Debug, Clone, PartialEq)]
struct Branch {
    start: bool,
    end: bool,
    pieces: Vec<Piece>,
}

fn parse_branch(src: &str) -> Branch {
    let mut chars: Vec<char> = src.chars().collect();
    let start = chars.first() == Some(&'^');
    if start {
        chars.remove(0);
    }
    let end = chars.last() == Some(&'$') && !(chars.len() >= 2 && chars.get(chars.len() - 2) == Some(&'\\'));
    if end {
        chars.pop();
    }
    let mut pieces = Vec::new();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        i += 1;
        let atom = match c {
            '.' => Atom::Any,
            '\\' => {
                let e = chars.get(i).copied().unwrap_or('\\');
                i += 1;
                match e {
                    'd' => Atom::Class(vec![('0', '9')], false),
                    'w' => Atom::Class(vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
                    's' => Atom::Class(vec![(' ', ' '), ('\t', '\t'), ('\n', '\n')], false),
                    other => Atom::Lit(other),
                }
            }
            '[' => {
                let mut neg = false;
                if chars.get(i) == Some(&'^') {
                    neg = true;
                    i += 1;
                }
                let mut ranges = Vec::new();
                let mut first = true;
                while let Some(&d) = chars.get(i) {
                    if d == ']' && !first {
                        break;
                    }
                    first = false;
                    i += 1;
                    let lo = if d == '\\' {
                        let e = chars.get(i).copied().unwrap_or('\\');
                        i += 1;
                        e
                    } else {
                        d
                    };
                    if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|x| *x != ']') {
                        let hi = chars.get(i + 1).copied().unwrap_or(lo);
                        i += 2;
                        ranges.push((lo, hi));
                    } else {
                        ranges.push((lo, lo));
                    }
                }
                i += 1; // ']'
                Atom::Class(ranges, neg)
            }
            other => Atom::Lit(other),
        };
        let rep = match chars.get(i) {
            Some('*') => Rep::Star,
            Some('+') => Rep::Plus,
            Some('?') => Rep::Opt,
            _ => Rep::One,
        };
        if rep != Rep::One {
            i += 1;
        }
        pieces.push(Piece { atom, rep });
    }
    Branch { start, end, pieces }
}

fn atom_matches(a: &Atom, c: char) -> bool {
    match a {
        Atom::Any => c != '\n',
        Atom::Lit(l) => *l == c,
        Atom::Class(r, neg) => r.iter().any(|(lo, hi)| *lo <= c && c <= *hi) != *neg,
    }
}

fn match_here(p: &[Piece], t: &[char], end: bool) -> bool {
    let Some((first, rest)) = p.split_first() else {
        return !end || t.is_empty();
    };
    match first.rep {
        Rep::One => {
            t.first().is_some_and(|c| atom_matches(&first.atom, *c))
                && match_here(rest, t.get(1..).unwrap_or_default(), end)
        }
        Rep::Opt => {
            (t.first().is_some_and(|c| atom_matches(&first.atom, *c))
                && match_here(rest, t.get(1..).unwrap_or_default(), end))
                || match_here(rest, t, end)
        }
        Rep::Star | Rep::Plus => {
            let min = usize::from(first.rep == Rep::Plus);
            let mut n = 0;
            while t.get(n).is_some_and(|c| atom_matches(&first.atom, *c)) {
                n += 1;
            }
            (min..=n).rev().any(|k| match_here(rest, t.get(k..).unwrap_or_default(), end))
        }
    }
}

/// Whether `pattern` matches anywhere in `text`.
pub fn search(pattern: &str, text: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    pattern.split('|').map(parse_branch).any(|b| {
        if b.start {
            match_here(&b.pieces, &t, b.end)
        } else {
            (0..=t.len()).any(|i| match_here(&b.pieces, t.get(i..).unwrap_or_default(), b.end))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::search;

    #[test]
    fn kinds() {
        assert!(search("rule", "lib rule"));
        assert!(search("lib", "lib rule"));
        assert!(!search("^bin", "lib rule"));
        assert!(search("_test rule$", "my_test rule"));
        assert!(search("java_.* rule", "java_library rule"));
        assert!(search("bin|my_test", "my_test rule"));
        assert!(!search("bin|my_test", "lib rule"));
        assert!(search("l[a-z]b", "lib rule"));
        assert!(!search("l[^i]b", "lib rule"));
        assert!(search("li?b", "lb"));
        assert!(search("x+y", "axxxy"));
        assert!(!search("x+y", "ay"));
        assert!(search("\\.java$", "//a:b.java"));
        assert!(!search("\\.java$", "//a:bxjava"));
        assert!(search("", "anything"));
    }
}
