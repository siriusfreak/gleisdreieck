//! Problems (hirschgarten `ProjectViewChecker.kt`, `ProjectViewSectionType.kt` checkers, `ProjectViewProblem.kt`)
//! and suppression comments (`ProjectViewSuppression.kt`).

use gd_bazelrc::flags;
use gd_core::{Diag, Severity, TextRange};

use crate::ValueType;
use crate::model::{self, enum_value, split_excludable};
use crate::sections::{self, BOOL_VARIANTS};
use crate::syntax::{Block, Parsed, Tk, slice};

/// Problem ids (`ProjectViewProblem.Id`); they are also the names used in `# suppress:` comments.
pub mod codes {
    pub const UNSUPPORTED_SECTION: &str = "unsupported_section";
    pub const INVALID_VALUE: &str = "invalid_value";
    pub const MISSING_PATH: &str = "missing_path";
    pub const UNKNOWN_FLAG: &str = "unknown_flag";
    pub const FLAG_NOT_ALLOWED: &str = "flag_not_allowed";
    pub const UNRESOLVED_IMPORT: &str = "unresolved_import";
    pub const DEPRECATION: &str = "deprecation";
    /// Parser errors (not suppressible).
    pub const SYNTAX: &str = "syntax";
}

/// Host answers the checks need. Paths are project-relative (normalised) or absolute as written.
pub(crate) struct CheckEnv<'a> {
    pub path_exists: &'a dyn Fn(&str) -> bool,
    pub import_exists: &'a dyn Fn(&str) -> bool,
}

/// The element a problem is reported on (for suppressions and fixes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Element {
    /// The section name of top-level block `block`.
    SectionName { block: usize },
    /// Item `item` of the section in block `block`.
    Item { block: usize, item: usize },
    /// The path (or keyword) of the import in block `block`.
    Import { block: usize },
}

#[derive(Debug, Clone)]
pub(crate) struct Problem {
    pub diag: Diag,
    pub element: Element,
    /// First-token indices of the element and its ancestors ([`element_chain`]), computed once per file walk.
    pub chain: Vec<usize>,
}

fn diag(range: TextRange, severity: Severity, code: &str, message: String) -> Diag {
    Diag::new(range, severity, code, message)
}

/// hirschgarten's checker for one value of a section of type `ty` (`-` handled for excludables).
fn check_value(name: &str, ty: ValueType, value: &str, range: TextRange, env: &CheckEnv<'_>) -> Option<Diag> {
    let (ty, v) = match ty {
        ValueType::ExcludableLabel => (ValueType::Label, split_excludable(value).1),
        ValueType::ExcludablePath => (ValueType::Path, split_excludable(value).1),
        t => (t, value),
    };
    match ty {
        ValueType::Bool | ValueType::Enum(_) => {
            let variants = match ty {
                ValueType::Enum(vs) => vs,
                _ => BOOL_VARIANTS,
            };
            let ok = match ty {
                ValueType::Bool => model::is_bool(v),
                _ => enum_value(variants, v).is_some(),
            };
            (!ok).then(|| {
                diag(
                    range,
                    Severity::Error,
                    codes::INVALID_VALUE,
                    format!("'{v}' is not one of the accepted variants: {}", variants.join(", ")),
                )
            })
        }
        ValueType::Int | ValueType::Label | ValueType::ExcludableLabel => {
            let ok = if ty == ValueType::Int { model::is_int(v) } else { model::is_label(v) };
            (!ok).then(|| diag(range, Severity::Error, codes::INVALID_VALUE, format!("Value '{v}' cannot be parsed")))
        }
        ValueType::Path | ValueType::ExcludablePath => {
            if !model::is_path(v) {
                return Some(diag(range, Severity::Error, codes::INVALID_VALUE, format!("'{v}' is not a valid path")));
            }
            let rules = sections::path_rules(name);
            if rules.inside_root && model::resolve_import(v).is_err() {
                return Some(diag(
                    range,
                    Severity::Error,
                    codes::INVALID_VALUE,
                    format!("The path {v} is outside of the project root. The plugin ignores this path."),
                ));
            }
            if rules.existing {
                let key = if v.starts_with('/') { v.to_string() } else { gd_core::paths::normalize(v) };
                if !(env.path_exists)(&key) {
                    return Some(diag(
                        range,
                        Severity::Warning,
                        codes::MISSING_PATH,
                        format!("Path '{v}' does not exist"),
                    ));
                }
            }
            None
        }
        ValueType::Flag(commands) => {
            let name_part = v.split_once('=').map_or(v, |(n, _)| n);
            // Deviation from hirschgarten: Starlark build settings (`--//x:y`, `--@r//:z`) are not reported.
            if flags::is_starlark_flag(name_part) && name_part != "--" {
                return None;
            }
            let Some(f) = flags::lookup(name_part) else {
                return Some(diag(range, Severity::Warning, codes::UNKNOWN_FLAG, format!("Unknown flag '{v}'")));
            };
            if commands.iter().any(|c| !f.flag.commands.iter().any(|fc| fc == c)) {
                let list: Vec<String> = commands.iter().map(|c| format!("'{c}'")).collect();
                return Some(diag(
                    range,
                    Severity::Warning,
                    codes::FLAG_NOT_ALLOWED,
                    format!("Flag '{v}' is not applicable to {}", list.join(", ")),
                ));
            }
            None
        }
        ValueType::Str | ValueType::Glob => None,
    }
}

/// All problems of a file, before suppressions (hirschgarten `ProjectViewChecker.Main`, in document order).
pub(crate) fn raw_problems(text: &str, p: &Parsed, env: &CheckEnv<'_>) -> Vec<Problem> {
    let blocks = p.blocks();
    let mut out = raw_problems_of(text, &blocks, env);
    // The blocks are built once per walk: per-problem rebuilding made large files quadratic.
    for pr in &mut out {
        pr.chain = element_chain(p, &blocks, pr.element);
    }
    out
}

fn raw_problems_of(text: &str, blocks: &[Block<'_>], env: &CheckEnv<'_>) -> Vec<Problem> {
    let mut out = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        match b {
            Block::Section { name, items, node } => {
                let name_range = name.map_or(node.range, |n| n.range);
                let sname = slice(text, name_range);
                let element = Element::SectionName { block: bi };
                let Some(def) = sections::find(sname) else {
                    out.push(Problem {
                        diag: diag(
                            name_range,
                            Severity::Warning,
                            codes::UNSUPPORTED_SECTION,
                            format!("Section '{sname}' is not supported and will be ignored"),
                        ),
                        element,
                        chain: Vec::new(),
                    });
                    continue;
                };
                for (ii, item) in items.iter().enumerate() {
                    let v = slice(text, item.range).trim();
                    if let Some(d) = check_value(def.name, def.ty, v, item.range, env) {
                        out.push(Problem {
                            diag: d,
                            element: Element::Item { block: bi, item: ii },
                            chain: Vec::new(),
                        });
                    }
                }
                if let Some(message) = def.deprecated {
                    let mut d = diag(name_range, Severity::Info, codes::DEPRECATION, message.to_string());
                    d.deprecated = true;
                    out.push(Problem { diag: d, element, chain: Vec::new() });
                }
            }
            Block::Import { optional, keyword, item, .. } => {
                let (path, range) = match item {
                    Some(i) => (slice(text, i.range).trim(), i.range),
                    None => ("", *keyword),
                };
                let unresolved = || {
                    format!(
                        "Imported project view '{path}' does not exist. Provide the file or use 'try_import' for an \
                         optional import."
                    )
                };
                let message = if path.is_empty() {
                    (!*optional).then(unresolved)
                } else {
                    match model::resolve_import(path) {
                        Err(_) => Some(format!(
                            "The path {path} is outside of the project root. The plugin ignores this path."
                        )),
                        Ok(target) => (!*optional && !(env.import_exists)(&target)).then(unresolved),
                    }
                };
                if let Some(m) = message {
                    out.push(Problem {
                        diag: diag(range, Severity::Error, codes::UNRESOLVED_IMPORT, m),
                        element: Element::Import { block: bi },
                        chain: Vec::new(),
                    });
                }
            }
            Block::Error => {}
        }
    }
    out
}

/// A `# suppress:` comment: its ids and the range of the id list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suppression {
    pub ids: Vec<String>,
    pub ids_range: TextRange,
    pub comment: TextRange,
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// `^#\s*suppress:\s*(\w+(?:\s*,\s*\w+)*)`.
pub(crate) fn parse_suppression(comment: &str, start: u32) -> Option<Suppression> {
    let b = comment.as_bytes();
    let mut i = 0;
    if b.first() != Some(&b'#') {
        return None;
    }
    i += 1;
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    comment.get(i..)?.strip_prefix("suppress:")?;
    i += "suppress:".len();
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    let list_start = i;
    let mut ids = Vec::new();
    let mut list_end;
    loop {
        let s = i;
        while b.get(i).copied().is_some_and(is_word) {
            i += 1;
        }
        if i == s {
            return None;
        }
        ids.push(comment.get(s..i)?.to_string());
        list_end = i;
        let mut j = i;
        while b.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        if b.get(j) != Some(&b',') {
            break;
        }
        j += 1;
        while b.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        if !b.get(j).copied().is_some_and(is_word) {
            break;
        }
        i = j;
    }
    let to32 = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    Some(Suppression {
        ids,
        ids_range: TextRange::new(start + to32(list_start), start + to32(list_end)),
        comment: TextRange::new(start, start + to32(comment.len())),
    })
}

/// Whether the token at `idx` is indented: the token before it is not a newline (the file start and a leading
/// byte-order mark count as a line start).
fn is_indented(p: &Parsed, idx: usize) -> bool {
    match idx.checked_sub(1).and_then(|i| p.tokens.get(i)) {
        None => false,
        Some(t) if t.kind == Tk::Newline => false,
        Some(t) => !(idx == 1 && t.range.start == 0 && t.kind == Tk::Whitespace && t.range.end == 3),
    }
}

/// hirschgarten `precedingComments`: the comments right above the element whose first token is `first`, with the
/// same indentation, without a blank line in between; nearest first.
pub(crate) fn preceding_suppressions(text: &str, p: &Parsed, first: usize) -> Vec<Suppression> {
    let indented = is_indented(p, first);
    let mut out = Vec::new();
    let mut newlines = 0;
    let mut i = first;
    while i > 0 {
        i -= 1;
        let Some(t) = p.tokens.get(i) else { break };
        match t.kind {
            Tk::Comment => {
                if is_indented(p, i) != indented {
                    break;
                }
                if let Some(s) = parse_suppression(slice(text, t.range), t.range.start) {
                    out.push(s);
                }
                newlines = 0;
            }
            Tk::Newline => {
                newlines += 1;
                if newlines > 1 {
                    break;
                }
            }
            Tk::Whitespace | Tk::Indent => {}
            _ => break,
        }
    }
    out
}

/// The first-token indices of the element and its ancestors (item → section; import path → import).
pub(crate) fn element_chain(p: &Parsed, blocks: &[Block<'_>], e: Element) -> Vec<usize> {
    let start_of = |r: TextRange| p.token_at_start(r.start);
    let mut out = Vec::new();
    match e {
        Element::SectionName { block } => {
            if let Some(Block::Section { node, .. }) = blocks.get(block) {
                out.extend(start_of(node.range));
            }
        }
        Element::Item { block, item } => {
            if let Some(Block::Section { node, items, .. }) = blocks.get(block) {
                if let Some(it) = items.get(item) {
                    out.extend(start_of(it.range));
                }
                out.extend(start_of(node.range));
            }
        }
        Element::Import { block } => {
            if let Some(Block::Import { node, item, .. }) = blocks.get(block) {
                if let Some(it) = item {
                    out.extend(start_of(it.range));
                }
                out.extend(start_of(node.range));
            }
        }
    }
    out
}

/// Errors are never suppressed (`isSuppressible`: severity below error).
pub(crate) fn is_suppressed(text: &str, p: &Parsed, problem: &Problem) -> bool {
    if problem.diag.severity == Severity::Error {
        return false;
    }
    problem
        .chain
        .iter()
        .flat_map(|&first| preceding_suppressions(text, p, first))
        .any(|s| s.ids.contains(&problem.diag.code))
}

/// Syntax errors plus the unsuppressed problems, in document order.
pub(crate) fn check(text: &str, p: &Parsed, env: &CheckEnv<'_>) -> Vec<Diag> {
    let mut out = crate::syntax::to_file(text, p).errors;
    out.extend(raw_problems(text, p, env).into_iter().filter(|pr| !is_suppressed(text, p, pr)).map(|pr| pr.diag));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppression_directives() {
        let s =
            parse_suppression("#suppress:unknown_flag , unsupported_section the CI image needs it, deprecation", 10)
                .unwrap();
        assert_eq!(s.ids, ["unknown_flag", "unsupported_section"]);
        assert_eq!(s.ids_range, TextRange::new(20, 20 + 34));
        let s = parse_suppression("# suppress: unknown_flag - unsupported_section", 0).unwrap();
        assert_eq!(s.ids, ["unknown_flag"]);
        assert!(parse_suppression("# suppress:", 0).is_none());
        assert!(parse_suppression("# suppressed: x", 0).is_none());
        assert!(parse_suppression("# x suppress: y", 0).is_none());
        let s = parse_suppression("# suppress: a,b", 0).unwrap();
        assert_eq!(s.ids, ["a", "b"]);
        assert_eq!(s.ids_range, TextRange::new(12, 15));
    }
}
