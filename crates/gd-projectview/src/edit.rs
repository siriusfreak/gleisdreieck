//! Text edits: quick fixes (hirschgarten `MergeIntoSectionQuickFix`, `ReplaceWithIndexQuickFix`, suppress actions),
//! the Add/Exclude directory actions (`ProjectViewPsiFileDirectories.kt`, `AddToProjectViewDirectoriesAction`,
//! `ExcludeFromProjectViewDirectoriesAction`), entry lookup and document links.
//!
//! Fixes are computed as a new document text (operations on the original offsets) and returned as one minimal
//! [`Edit`].

use gd_core::{Edit, Fix, Severity, TextRange, paths};

use crate::check::{self, CheckEnv, Element, Problem};
use crate::model;
use crate::sections::{self, DeprecationFix};
use crate::syntax::{self, Block, Parsed, Tk, slice};
use gd_bazelrc::psi::{Child, NodeKind};

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Applies non-overlapping `(range, replacement)` operations given on the original offsets.
pub(crate) fn apply_ops(text: &str, mut ops: Vec<(TextRange, String)>) -> String {
    ops.sort_by(|a, b| b.0.start.cmp(&a.0.start).then(b.0.end.cmp(&a.0.end)));
    let mut s = text.to_string();
    for (r, rep) in ops {
        let (a, b) = (r.start as usize, r.end as usize);
        if a <= b && b <= s.len() && s.is_char_boundary(a) && s.is_char_boundary(b) {
            s.replace_range(a..b, &rep);
        }
    }
    s
}

/// The minimal single edit turning `old` into `new` (common prefix and suffix kept).
pub(crate) fn diff_edit(old: &str, new: &str) -> Option<Edit> {
    if old == new {
        return None;
    }
    let mut pre = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !(old.is_char_boundary(pre) && new.is_char_boundary(pre)) {
        pre -= 1;
    }
    let max_suf = (old.len() - pre).min(new.len() - pre);
    let mut suf = old.bytes().rev().zip(new.bytes().rev()).take(max_suf).take_while(|(a, b)| a == b).count();
    while !(old.is_char_boundary(old.len() - suf) && new.is_char_boundary(new.len() - suf)) {
        suf -= 1;
    }
    Some(Edit {
        range: TextRange::new(to32(pre), to32(old.len() - suf)),
        text: new.get(pre..new.len() - suf).unwrap_or("").to_string(),
    })
}

fn fix(title: String, old: &str, new: &str, preferred: bool) -> Option<Fix> {
    diff_edit(old, new).map(|e| Fix { title, edits: vec![e], preferred })
}

/// A section block with its pieces.
struct Sec {
    range: TextRange,
    name: String,
    name_range: TextRange,
    colon: Option<TextRange>,
    /// hirschgarten `contentLines`: non-blank items and comments, up to the last item or indented comment.
    content: Vec<(TextRange, String)>,
    items: Vec<(TextRange, String)>,
}

fn sections_of(text: &str, p: &Parsed) -> Vec<Option<Sec>> {
    p.blocks()
        .iter()
        .map(|b| {
            let Block::Section { node, name, items } = b else { return None };
            let name_range = name.map_or(TextRange::new(node.range.start, node.range.start), |n| n.range);
            let mut colon = None;
            let mut lines: Vec<(TextRange, String, bool)> = Vec::new();
            for c in &node.children {
                match c {
                    Child::Token(i) => {
                        let Some(t) = p.tokens.get(*i) else { continue };
                        if t.kind == Tk::Colon && colon.is_none() {
                            colon = Some(t.range);
                        }
                        if t.kind == Tk::Comment {
                            let indented = i
                                .checked_sub(1)
                                .and_then(|j| p.tokens.get(j))
                                .is_some_and(|prev| prev.kind == Tk::Whitespace);
                            lines.push((t.range, slice(text, t.range).to_string(), indented));
                        }
                    }
                    Child::Node(n) => {
                        if n.kind == NodeKind::Node(syntax::Nk::SectionItem) {
                            let s = slice(text, n.range).trim();
                            if !s.is_empty() {
                                lines.push((n.range, s.to_string(), true));
                            }
                        }
                    }
                }
            }
            let keep = lines.iter().rposition(|(_, _, keep)| *keep).map_or(0, |i| i + 1);
            lines.truncate(keep);
            Some(Sec {
                range: node.range,
                name: slice(text, name_range).to_string(),
                name_range,
                colon,
                content: lines.into_iter().map(|(r, s, _)| (r, s)).collect(),
                items: items.iter().map(|i| (i.range, slice(text, i.range).trim().to_string())).collect(),
            })
        })
        .collect()
}

/// hirschgarten `deleteContent`: from the section start through the newline after its last content line.
fn delete_content_range(text: &str, p: &Parsed, s: &Sec) -> TextRange {
    let last = s.content.last().map(|(r, _)| *r).or(s.colon).unwrap_or(s.name_range);
    let mut end = last.end;
    if let Some(i) = p.tokens.iter().position(|t| t.range.start == last.end)
        && p.tokens.get(i).is_some_and(|t| t.kind == Tk::Newline)
    {
        end += 1;
    } else if text.as_bytes().get(last.end as usize) == Some(&b'\n') {
        end += 1;
    }
    TextRange::new(s.range.start, end.max(s.range.start))
}

/// hirschgarten `MergeIntoSectionQuickFix`.
fn merge_into(text: &str, p: &Parsed, secs: &[Option<Sec>], src: usize, target_name: &str) -> String {
    let Some(Some(s)) = secs.get(src) else { return text.to_string() };
    let target = secs.iter().enumerate().find(|(i, t)| *i != src && t.as_ref().is_some_and(|t| t.name == target_name));
    let Some((_, Some(t))) = target else {
        return apply_ops(text, vec![(s.name_range, target_name.to_string())]);
    };
    let mut ops = Vec::new();
    if !s.content.is_empty() {
        let anchor = t.content.last().map(|(r, _)| *r).or(t.colon).unwrap_or(t.name_range);
        let lines: Vec<&str> = s.content.iter().map(|(_, l)| l.as_str()).collect();
        ops.push((TextRange::new(anchor.end, anchor.end), format!("\n  {}", lines.join("\n  "))));
    }
    ops.push((delete_content_range(text, p, s), String::new()));
    apply_ops(text, ops)
}

/// hirschgarten `ReplaceWithIndexQuickFix` invoked on the section of block `element`.
fn replace_with_index(text: &str, p: &Parsed, secs: &[Option<Sec>], element: usize) -> String {
    let find = |name: &str| secs.iter().position(|s| s.as_ref().is_some_and(|s| s.name == name));
    let all = find("index_all_files_in_directories");
    let additional = find("index_additional_files_in_directories");
    let target = find("index");
    let get = |i: Option<usize>| i.and_then(|i| secs.get(i)).and_then(Option::as_ref);
    let empty_target = target.filter(|_| get(target).is_some_and(|t| t.items.iter().all(|(_, s)| s.trim().is_empty())));
    let all_true = get(all).is_some_and(|s| matches!(s.items.as_slice(), [(_, v)] if v == "true"));
    let replacement = if target.is_some() && empty_target.is_none() {
        None
    } else if all_true {
        Some("index: *\n".to_string())
    } else {
        get(additional)
            .filter(|s| !s.content.is_empty())
            .map(|s| s.content.iter().fold("index:\n".to_string(), |acc, (_, l)| format!("{acc}  {l}\n")))
    };
    let Some(Some(el)) = secs.get(element) else { return text.to_string() };
    let mut ops = Vec::new();
    if let Some(r) = replacement {
        ops.push((TextRange::new(el.range.start, el.range.start), r));
    }
    let mut targets: Vec<usize> = vec![element];
    targets.extend(all);
    targets.extend(additional);
    targets.extend(empty_target);
    targets.sort_unstable();
    targets.dedup();
    for i in targets {
        if let Some(Some(s)) = secs.get(i) {
            ops.push((delete_content_range(text, p, s), String::new()));
        }
    }
    apply_ops(text, ops)
}

fn line_start(text: &str, off: u32) -> u32 {
    text.get(..off as usize).and_then(|s| s.rfind('\n')).map_or(0, |i| to32(i + 1))
}

/// "Suppress '<id>' for section/item": extend the nearest suppression comment above, or add one. Returns the single
/// insertion (built directly: copying and diffing the whole text per problem made large selections quadratic).
fn suppress(text: &str, p: &Parsed, first_token: usize, id: &str) -> Option<Edit> {
    if let Some(s) = check::preceding_suppressions(text, p, first_token).first() {
        return Some(Edit { range: TextRange::new(s.ids_range.end, s.ids_range.end), text: format!(", {id}") });
    }
    let t = p.tokens.get(first_token)?;
    let ls = line_start(text, t.range.start);
    let indent = text.get(ls as usize..t.range.start as usize).unwrap_or("");
    let indent: String = indent.chars().filter(|c| *c == ' ' || *c == '\t').collect();
    Some(Edit { range: TextRange::new(ls, ls), text: format!("{indent}# suppress: {id}\n") })
}

fn intersects(a: TextRange, b: TextRange) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// The deprecation quick fix of a problem, if any.
fn deprecation_fix(text: &str, p: &Parsed, secs: &[Option<Sec>], pr: &Problem) -> Option<Fix> {
    let Element::SectionName { block } = pr.element else { return None };
    if pr.diag.code != check::codes::DEPRECATION {
        return None;
    }
    let s = secs.get(block)?.as_ref()?;
    match sections::deprecation_fix(&s.name)? {
        DeprecationFix::MergeInto(target) => {
            fix(format!("Replace with {target}"), text, &merge_into(text, p, secs, block, target), true)
        }
        DeprecationFix::ReplaceWithIndex => {
            fix("Replace with index".to_string(), text, &replace_with_index(text, p, secs, block), true)
        }
    }
}

/// Fixes of a problem: the deprecation fix, then the suppress actions (warnings only).
fn problem_fixes(text: &str, p: &Parsed, secs: &[Option<Sec>], pr: &Problem) -> Vec<Fix> {
    let mut out: Vec<Fix> = deprecation_fix(text, p, secs, pr).into_iter().collect();
    if pr.diag.severity == Severity::Error {
        return out;
    }
    let chain = &pr.chain;
    let id = pr.diag.code.as_str();
    if let Element::Item { .. } = pr.element
        && let Some(&item_tok) = chain.first()
        && item_tok.checked_sub(1).and_then(|i| p.tokens.get(i)).is_some_and(|t| t.kind == Tk::Indent)
    {
        out.extend(suppress(text, p, item_tok, id).map(|e| Fix {
            title: format!("Suppress '{id}' for item"),
            edits: vec![e],
            preferred: false,
        }));
    }
    if matches!(pr.element, Element::Item { .. } | Element::SectionName { .. })
        && let Some(&sec_tok) = chain.last()
    {
        out.extend(suppress(text, p, sec_tok, id).map(|e| Fix {
            title: format!("Suppress '{id}' for section"),
            edits: vec![e],
            preferred: false,
        }));
    }
    out
}

/// Diagnostics with their deprecation fixes attached.
pub(crate) fn diagnostics(text: &str, env: &CheckEnv<'_>) -> Vec<gd_core::Diag> {
    let p = syntax::parse_tree(text);
    let secs = sections_of(text, &p);
    let mut out = syntax::to_file(text, &p).errors;
    for pr in check::raw_problems(text, &p, env) {
        if check::is_suppressed(text, &p, &pr) {
            continue;
        }
        let mut d = pr.diag.clone();
        d.fixes.extend(deprecation_fix(text, &p, &secs, &pr));
        out.push(d);
    }
    out
}

/// See [`crate::code_actions`].
pub(crate) fn code_actions(text: &str, range: TextRange) -> Vec<Fix> {
    let p = syntax::parse_tree(text);
    let secs = sections_of(text, &p);
    let env = CheckEnv { path_exists: &|_| true, import_exists: &|_| true };
    let mut out = Vec::new();
    for pr in check::raw_problems(text, &p, &env) {
        if intersects(pr.diag.range, range) && !check::is_suppressed(text, &p, &pr) {
            out.extend(problem_fixes(text, &p, &secs, &pr));
        }
    }
    // Duplicate list sections: merge a later occurrence into the first one.
    for (i, s) in secs.iter().enumerate() {
        let Some(s) = s else { continue };
        let Some(def) = sections::find(&s.name) else { continue };
        if !def.list || !intersects(s.range.cover(s.name_range), range) {
            continue;
        }
        let first = secs.iter().position(|o| o.as_ref().is_some_and(|o| o.name == s.name));
        if first.is_some_and(|f| f < i) {
            let new = merge_into(text, &p, &secs, i, &s.name);
            out.extend(fix(format!("Merge into the first '{}' section", s.name), text, &new, false));
        }
    }
    out
}

/// `./a/`, `a/.` → `a`; `""` → `.`.
pub(crate) fn norm_dir(p: &str) -> String {
    paths::normalize(p.trim())
}

fn directories_items(text: &str) -> (Option<usize>, Vec<(TextRange, bool, String)>) {
    let p = syntax::parse_tree(text);
    let secs = sections_of(text, &p);
    let idx = secs.iter().position(|s| s.as_ref().is_some_and(|s| s.name == "directories"));
    let items = idx
        .and_then(|i| secs.get(i))
        .and_then(Option::as_ref)
        .map(|s| {
            s.items
                .iter()
                .map(|(r, t)| {
                    let (ex, v) = model::split_excludable(t);
                    (*r, ex, norm_dir(v))
                })
                .collect()
        })
        .unwrap_or_default();
    (idx, items)
}

fn add_directory_item(text: &str, item: &str) -> String {
    let p = syntax::parse_tree(text);
    let secs = sections_of(text, &p);
    match secs.iter().flatten().find(|s| s.name == "directories") {
        None => apply_ops(text, vec![(TextRange::new(0, 0), format!("directories:\n  {item}\n\n"))]),
        Some(s) => {
            let anchor = s.items.last().map(|(r, _)| *r).or(s.colon).unwrap_or(s.name_range);
            apply_ops(text, vec![(TextRange::new(anchor.end, anchor.end), format!("\n  {item}"))])
        }
    }
}

fn remove_directory_items(text: &str, dir: &str, excluded: bool) -> String {
    let p = syntax::parse_tree(text);
    let secs = sections_of(text, &p);
    let Some(s) = secs.iter().flatten().find(|s| s.name == "directories") else { return text.to_string() };
    let mut ops = Vec::new();
    for (r, t) in &s.items {
        let (ex, v) = model::split_excludable(t);
        if ex != excluded || norm_dir(v) != dir {
            continue;
        }
        let ls = line_start(text, r.start);
        let own_line = text.get(ls as usize..r.start as usize).is_some_and(|b| b.trim().is_empty());
        if own_line {
            let end = if text.as_bytes().get(r.end as usize..).is_some_and(|rest| {
                let ws = rest.iter().take_while(|c| **c == b' ' || **c == b'\t' || **c == b'\r').count();
                rest.get(ws) == Some(&b'\n')
            }) {
                text.get(r.end as usize..).and_then(|rest| rest.find('\n')).map_or(r.end, |i| r.end + to32(i) + 1)
            } else {
                r.end
            };
            ops.push((TextRange::new(ls, end), String::new()));
        } else {
            // Inline item (`directories: x`): drop it with the space before it.
            let from = s.colon.map_or(r.start, |c| c.end);
            ops.push((TextRange::new(from, r.end), String::new()));
        }
    }
    apply_ops(text, ops)
}

/// The nearest strict ancestor of `dir` in `set` (`.` is the ancestor of everything).
fn nearest_parent<'a>(dir: &str, set: &'a [String]) -> Option<&'a str> {
    set.iter()
        .filter(|c| c.as_str() != dir && (c.as_str() == "." || dir.starts_with(&format!("{c}/"))))
        .max_by_key(|c| if c.as_str() == "." { 0 } else { c.len() + 1 })
        .map(String::as_str)
}

/// See [`crate::edit_directories`].
pub(crate) fn edit_directories(text: &str, project_rel_dir: &str, include: bool) -> Vec<Edit> {
    let dir = norm_dir(project_rel_dir);
    if dir.starts_with('/') || dir.starts_with("..") {
        return Vec::new();
    }
    let (_, items) = directories_items(text);
    let empty = items.is_empty();
    let mut includes: Vec<String> = items.iter().filter(|(_, ex, _)| !ex).map(|(_, _, d)| d.clone()).collect();
    let excludes: Vec<String> = items.iter().filter(|(_, ex, _)| *ex).map(|(_, _, d)| d.clone()).collect();
    if empty && !include {
        // Deviation: an empty `directories` section means `.` (hirschgarten hides the action in that case).
        includes.push(".".to_string());
    }
    let mut all = includes.clone();
    all.extend(excludes.iter().cloned());
    let nearest = nearest_parent(&dir, &all);
    let in_includes = |d: Option<&str>| d.is_some_and(|d| includes.iter().any(|i| i == d));
    let in_excludes = |d: Option<&str>| d.is_some_and(|d| excludes.iter().any(|i| i == d));
    let mut new = text.to_string();
    if include {
        let not_included = !in_includes(nearest);
        let explicitly_excluded = excludes.contains(&dir);
        if !explicitly_excluded && !not_included {
            return Vec::new();
        }
        if items.iter().any(|(_, ex, d)| !ex && *d == dir) {
            return Vec::new();
        }
        if empty {
            new = add_directory_item(&new, ".");
        }
        if explicitly_excluded {
            new = remove_directory_items(&new, &dir, true);
        }
        // Adding the root to an empty section: the `.` added above is the entry (hirschgarten adds it twice).
        if not_included && !(empty && dir == ".") {
            new = add_directory_item(&new, &dir);
        }
    } else {
        if in_excludes(nearest) {
            return Vec::new();
        }
        let explicitly_included = includes.contains(&dir) && !(empty && dir == ".");
        let included = in_includes(nearest);
        if !explicitly_included && !included {
            return Vec::new();
        }
        if items.iter().any(|(_, ex, d)| *ex && *d == dir) {
            return Vec::new();
        }
        if empty {
            new = add_directory_item(&new, ".");
        }
        if explicitly_included {
            new = remove_directory_items(&new, &dir, false);
        }
        if included {
            new = add_directory_item(&new, &format!("-{dir}"));
        }
    }
    diff_edit(text, &new).into_iter().collect()
}

/// See [`crate::line_of_entry`].
pub(crate) fn line_of_entry(text: &str, section: &str, value: &str) -> Option<TextRange> {
    let file = crate::parse(text);
    let want = value.trim();
    let loose = |s: &str| {
        let (ex, v) = model::split_excludable(s.trim());
        (ex, norm_dir(v.trim_start_matches("//")))
    };
    let secs: Vec<&crate::Section> = file.sections.iter().filter(|s| s.name == section).collect();
    secs.iter()
        .flat_map(|s| s.items.iter())
        .find(|(t, _)| t == want)
        .or_else(|| secs.iter().flat_map(|s| s.items.iter()).find(|(t, _)| loose(t) == loose(want)))
        .map(|(_, r)| *r)
}

/// See [`crate::document_links`].
pub(crate) fn document_links(text: &str) -> Vec<(TextRange, String)> {
    let file = crate::parse(text);
    let mut out: Vec<(TextRange, String)> = Vec::new();
    for (_, path, range) in &file.imports {
        if !path.is_empty()
            && let Ok(p) = model::resolve_import(path)
        {
            out.push((*range, p));
        }
    }
    for s in file.sections.iter().filter(|s| s.name == "import_run_configurations") {
        for (t, r) in &s.items {
            if let Ok(p) = model::resolve_import(t) {
                out.push((*r, p));
            }
        }
    }
    out.sort_by_key(|(r, _)| r.start);
    out
}
