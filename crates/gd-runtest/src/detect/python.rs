//! Python gutter scanner (§4.5.2, HG `PythonBazelRunUtils.kt`): pytest functions/classes (`test*`, `Test*`),
//! `unittest.TestCase` subclasses (base expression text ending in `TestCase`, or a class of this file that is one) and
//! their `test*` methods, and the top-level `if __name__ == "__main__":`.

use super::{Entry, EntryKind};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    /// `chain`: `Outer::Inner` for nested pytest classes.
    Class {
        name: String,
        chain: String,
        unittest: bool,
        pytest: bool,
        line: u32,
        has_tests: bool,
    },
    Func,
}

/// One logical line: physical lines joined while brackets are open or a line ends in `\`.
struct Logical {
    line: u32,
    indent: usize,
    text: String,
}

/// Splits `text` into logical lines with comments removed; triple-quoted strings become `""`, other strings keep at
/// most 64 characters of content.
fn logical_lines(text: &str) -> Vec<Logical> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_line = 0u32;
    let mut cur_indent = 0usize;
    let mut brackets = 0usize;
    let mut line = 0u32;
    let mut at_line_start = true;
    let mut indent = 0usize;
    let mut continued = false;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let flush = |cur: &mut String, out: &mut Vec<Logical>, l: u32, ind: usize| {
        if !cur.trim().is_empty() {
            out.push(Logical { line: l, indent: ind, text: std::mem::take(cur) });
        }
        cur.clear();
    };
    while let Some(&c) = chars.get(i) {
        if at_line_start {
            if c == ' ' || c == '\t' {
                indent += if c == '\t' { 8 - indent % 8 } else { 1 };
                i += 1;
                continue;
            }
            at_line_start = false;
            if cur.is_empty() && brackets == 0 && !continued {
                cur_line = line;
                cur_indent = indent;
            }
        }
        match c {
            '\n' => {
                line += 1;
                i += 1;
                at_line_start = true;
                indent = 0;
                let ends_with_backslash = cur.ends_with('\\');
                if ends_with_backslash {
                    cur.pop();
                }
                continued = ends_with_backslash;
                if brackets == 0 && !continued {
                    flush(&mut cur, &mut out, cur_line, cur_indent);
                } else {
                    cur.push(' ');
                }
            }
            '#' => {
                while chars.get(i).is_some_and(|&n| n != '\n') {
                    i += 1;
                }
            }
            '\'' | '"' => {
                let triple = chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c);
                i += if triple { 3 } else { 1 };
                let start = i;
                loop {
                    match chars.get(i) {
                        None => break,
                        Some('\\') => i += 2,
                        Some('\n') if !triple => break,
                        Some('\n') => {
                            line += 1;
                            i += 1;
                        }
                        Some(&q) if q == c => {
                            if !triple {
                                i += 1;
                                break;
                            }
                            if chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c) {
                                i += 3;
                                break;
                            }
                            i += 1;
                        }
                        Some(_) => i += 1,
                    }
                }
                cur.push(c);
                if !triple {
                    // Keep short single-line contents (`"__main__"`); drop the closing quote.
                    let end = i.saturating_sub(1).max(start);
                    cur.extend(chars.get(start..end).unwrap_or(&[]).iter().take(64));
                }
                cur.push(c);
            }
            '(' | '[' | '{' => {
                brackets += 1;
                cur.push(c);
                i += 1;
            }
            ')' | ']' | '}' => {
                brackets = brackets.saturating_sub(1);
                cur.push(c);
                i += 1;
            }
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut out, cur_line, cur_indent);
    out
}

fn ident_prefix(s: &str) -> &str {
    let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len());
    s.get(..end).unwrap_or("")
}

pub(crate) fn scan(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    // (indent, scope)
    let mut stack: Vec<(usize, Scope)> = Vec::new();
    let mut unittest_classes: Vec<String> = Vec::new();
    for l in logical_lines(text) {
        while stack.last().is_some_and(|(ind, _)| l.indent <= *ind) {
            if let Some((_, s)) = stack.pop() {
                close(s, &mut out);
            }
        }
        let t = l.text.trim();
        if let Some(rest) = t.strip_prefix("class ") {
            let rest = rest.trim_start();
            let name = ident_prefix(rest).to_string();
            if name.is_empty() {
                continue;
            }
            let after = rest.get(name.len()..).unwrap_or("").trim_start();
            let bases: Vec<String> = after
                .strip_prefix('(')
                .and_then(|b| b.rsplit_once(')'))
                .map(|(b, _)| b.split(',').map(|x| x.trim().to_string()).collect())
                .unwrap_or_default();
            let unittest = bases.iter().any(|b| b.ends_with("TestCase") || unittest_classes.contains(b));
            // Only module-level classes and classes nested in pytest classes are collected.
            let parent_ok = match stack.last() {
                None => true,
                Some((_, Scope::Class { pytest, .. })) => *pytest,
                Some((_, Scope::Func)) => false,
            };
            let pytest = !unittest && name.starts_with("Test") && parent_ok;
            if unittest && stack.is_empty() {
                unittest_classes.push(name.clone());
            }
            let chain = match class_chain(&stack) {
                c if c.is_empty() => name.clone(),
                c => format!("{c}::{name}"),
            };
            let scope = Scope::Class {
                name,
                chain,
                unittest: unittest && stack.is_empty(),
                pytest,
                line: l.line,
                has_tests: false,
            };
            stack.push((l.indent, scope));
            continue;
        }
        let def = t.strip_prefix("async ").map(str::trim_start).unwrap_or(t).strip_prefix("def ");
        if let Some(rest) = def {
            let name = ident_prefix(rest.trim_start()).to_string();
            if name.starts_with("test") {
                let classes: Vec<&Scope> = stack.iter().map(|(_, s)| s).collect();
                match classes.last() {
                    None => out.push(Entry { line: l.line, kind: EntryKind::PyTestFunc { class: None, func: name } }),
                    Some(Scope::Class { name: cls, unittest: true, .. }) => {
                        out.push(Entry {
                            line: l.line,
                            kind: EntryKind::UnittestMethod { class: cls.clone(), method: name },
                        });
                        mark_tests(&mut stack);
                    }
                    Some(Scope::Class { pytest: true, .. }) => {
                        let chain = class_chain(&stack);
                        out.push(Entry {
                            line: l.line,
                            kind: EntryKind::PyTestFunc { class: Some(chain), func: name },
                        });
                        mark_tests(&mut stack);
                    }
                    _ => {}
                }
            }
            stack.push((l.indent, Scope::Func));
            continue;
        }
        if l.indent == 0 && is_if_name_main(t) {
            out.push(Entry { line: l.line, kind: EntryKind::Main });
        }
    }
    while let Some((_, s)) = stack.pop() {
        close(s, &mut out);
    }
    out.sort_by_key(|a| a.line);
    out
}

fn class_chain(stack: &[(usize, Scope)]) -> String {
    stack
        .iter()
        .filter_map(|(_, s)| match s {
            Scope::Class { chain, .. } => Some(chain.as_str()),
            Scope::Func => None,
        })
        .next_back()
        .map(str::to_string)
        .unwrap_or_default()
}

fn mark_tests(stack: &mut [(usize, Scope)]) {
    for (_, s) in stack.iter_mut() {
        if let Scope::Class { has_tests, .. } = s {
            *has_tests = true;
        }
    }
}

fn close(s: Scope, out: &mut Vec<Entry>) {
    if let Scope::Class { name, chain, unittest, pytest, line, has_tests } = s {
        if unittest {
            out.push(Entry { line, kind: EntryKind::UnittestClass { class: name } });
        } else if pytest && has_tests {
            out.push(Entry { line, kind: EntryKind::PyTestClass { class: chain } });
        }
    }
}

/// `if __name__ == "__main__":` (either quote style, either operand order).
fn is_if_name_main(t: &str) -> bool {
    let Some(cond) = t.strip_prefix("if").and_then(|r| r.trim().strip_suffix(':')) else { return false };
    let cond: String = cond.chars().filter(|c| !c.is_whitespace() && *c != '(' && *c != ')').collect();
    ["__name__==\"__main__\"", "\"__main__\"==__name__", "__name__=='__main__'", "'__main__'==__name__"]
        .contains(&cond.as_str())
}
