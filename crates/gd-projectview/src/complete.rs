//! Completion and hover (hirschgarten `ProjectViewSectionCompletionContributor`, `ProjectViewSectionItemCompletion…`,
//! `FlagCompletionProvider`, `TargetCompletionProvider`, `PathCompletionProviders`, `SimpleCompletionProvider`,
//! `ProjectViewSectionDocumentationTargetProviders`, `ProjectViewFlagDocumentationTargetProvider`).

use std::collections::BTreeSet;

use gd_bazelrc::flags;
use gd_core::{CompletionCandidate, CompletionKind, HoverContent, TextRange};

use crate::sections::{self, BOOL_VARIANTS, KNOWN_RULE_SETS};
use crate::{PvContext, ValueType};

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Most candidates offered for targets / directories (the host filters further).
const MAX_CANDIDATES: usize = 2000;

/// The section a caret line belongs to: `(section name, header line start, colon offset)`.
fn enclosing_section(text: &str, line_start: usize) -> Option<(String, usize, usize)> {
    let mut ls = line_start;
    loop {
        let line_end = text.get(ls..).and_then(|r| r.find('\n')).map_or(text.len(), |i| ls + i);
        let line = text.get(ls..line_end).unwrap_or("");
        let first = line.as_bytes().first().copied();
        let starts_block = first.is_some_and(|c| !c.is_ascii_whitespace() && c != b'#')
            && !(ls == 0 && line.starts_with('\u{feff}') && line.len() == 3);
        if starts_block {
            let line = line.trim_start_matches('\u{feff}');
            let skip = text.get(ls..line_end).map_or(0, |l| l.len() - line.len());
            let name_len = line.find(|c: char| c == ':' || c.is_whitespace()).unwrap_or(line.len());
            if line.as_bytes().get(name_len) == Some(&b':') {
                let name = line.get(..name_len).unwrap_or("").to_string();
                return Some((name, ls, ls + skip + name_len));
            }
            return None;
        }
        if ls == 0 {
            return None;
        }
        ls = text.get(..ls - 1).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1);
    }
}

fn candidate(label: String, insert: String, kind: CompletionKind, replace: TextRange) -> CompletionCandidate {
    CompletionCandidate { label, insert, kind, replace: Some(replace), ..Default::default() }
}

/// See [`crate::completions`].
pub(crate) fn completions(text: &str, offset: u32, ctx: &PvContext) -> Vec<CompletionCandidate> {
    let off = (offset as usize).min(text.len());
    if !text.is_char_boundary(off) {
        return Vec::new();
    }
    let ls = text.get(..off).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1);
    let prefix = text.get(ls..off).unwrap_or("");
    let bare = prefix.trim_start_matches('\u{feff}');
    let bom = prefix.len() - bare.len();

    // Column 0, no colon yet: section names and import keywords.
    if !bare.starts_with([' ', '\t', '#']) && !bare.contains(':') && !bare.contains(' ') {
        let replace = TextRange::new(to32(ls + bom), to32(off));
        let mut out: Vec<CompletionCandidate> = ["import", "try_import"]
            .iter()
            .map(|k| {
                let mut c = candidate((*k).to_string(), format!("{k} "), CompletionKind::Keyword, replace);
                c.detail = Some(if *k == "import" { "required import" } else { "optional import" }.to_string());
                c
            })
            .collect();
        for s in &sections::SECTIONS {
            let insert = if s.list { format!("{}:\n  $0", s.name) } else { format!("{}: $0", s.name) };
            let mut c = candidate(s.name.to_string(), insert, CompletionKind::Property, replace);
            c.snippet = true;
            c.filter = Some(s.name.to_string());
            c.doc_markdown = Some(s.doc_markdown.to_string());
            if let Some(d) = s.deprecated {
                c.detail = Some(format!("deprecated: {d}"));
                c.sort = Some(format!("z{}", s.name));
            } else {
                c.sort = Some(format!("a{}", s.name));
            }
            out.push(c);
        }
        return out;
    }

    // A value position: the header line after the colon, or an indented line below it.
    let Some((name, header_ls, colon)) = enclosing_section(text, ls) else { return Vec::new() };
    if header_ls == ls && off <= colon {
        return Vec::new();
    }
    let Some(def) = sections::find(&name) else { return Vec::new() };
    let item_start = if header_ls == ls {
        let after = text.get(colon + 1..off).unwrap_or("");
        colon + 1 + (after.len() - after.trim_start().len())
    } else {
        ls + (prefix.len() - prefix.trim_start().len())
    };
    let typed = text.get(item_start..off).unwrap_or("");
    if typed.starts_with('#') {
        return Vec::new();
    }
    let replace = TextRange::new(to32(item_start), to32(off));
    let present: BTreeSet<String> = crate::parse(text)
        .sections
        .iter()
        .filter(|s| s.name == name)
        .flat_map(|s| s.items.iter().map(|(t, _)| t.clone()))
        .filter(|t| t.as_str() != typed)
        .collect();
    let (dash, typed_value) = match typed.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", typed),
    };
    let simple = |values: &[&str]| -> Vec<CompletionCandidate> {
        values.iter().map(|v| candidate((*v).to_string(), (*v).to_string(), CompletionKind::Value, replace)).collect()
    };
    match def.ty {
        ValueType::Bool => simple(BOOL_VARIANTS),
        ValueType::Enum(vs) => simple(vs),
        ValueType::Flag(commands) => {
            let mut out = Vec::new();
            for f in flags::all() {
                if !commands.iter().all(|c| f.commands.iter().any(|fc| fc == c)) {
                    continue;
                }
                for (key, _, _) in f.keys() {
                    if present.contains(&key) {
                        continue;
                    }
                    let mut c = candidate(key.clone(), key, CompletionKind::Property, replace);
                    c.detail = f.value_help.clone();
                    c.doc_markdown = Some(flags::short_help(f));
                    out.push(c);
                }
            }
            out
        }
        ValueType::Label | ValueType::ExcludableLabel => {
            let dash = if def.ty == ValueType::ExcludableLabel { dash } else { "" };
            (ctx.target_labels)(typed_value)
                .into_iter()
                .filter(|l| !present.contains(&format!("{dash}{l}")))
                .take(MAX_CANDIDATES)
                .map(|l| {
                    let ins = format!("{dash}{l}");
                    let mut c = candidate(ins.clone(), ins, CompletionKind::Value, replace);
                    c.filter = Some(c.insert.clone());
                    c
                })
                .collect()
        }
        ValueType::ExcludablePath => {
            let dir_prefix = typed_value.trim_start_matches("./");
            let mut dirs: BTreeSet<String> = BTreeSet::new();
            dirs.insert(".".to_string());
            for l in (ctx.target_labels)(&format!("//{dir_prefix}")) {
                let Ok(label) = gd_label::parse(&l) else { continue };
                if !matches!(label.repo, Some(gd_label::Repo::Main)) {
                    continue;
                }
                let mut pkg = label.package_path();
                while !pkg.is_empty() {
                    dirs.insert(pkg.clone());
                    pkg = pkg.rsplit_once('/').map_or(String::new(), |(a, _)| a.to_string());
                }
                if dirs.len() > MAX_CANDIDATES {
                    break;
                }
            }
            dirs.into_iter()
                .map(|d| format!("{dash}{d}"))
                .filter(|d| !present.contains(d))
                .map(|d| {
                    let mut c = candidate(d.clone(), d, CompletionKind::Folder, replace);
                    c.filter = Some(c.insert.clone());
                    c
                })
                .collect()
        }
        ValueType::Str if name == "enabled_rules" => {
            simple(KNOWN_RULE_SETS).into_iter().filter(|c| !present.contains(&c.label)).collect()
        }
        _ => Vec::new(),
    }
}

/// See [`crate::hover`].
pub(crate) fn hover(text: &str, offset: u32) -> Option<HoverContent> {
    let file = crate::parse(text);
    let inside = |r: TextRange| r.start <= offset && offset <= r.end;
    for s in &file.sections {
        if inside(s.name_range) {
            let def = sections::find(&s.name)?;
            let mut md = format!("**{}**\n\n---\n\n{}", def.name, def.doc_markdown);
            if let Some(d) = def.deprecated {
                md.push_str(&format!("\n\n**Deprecated:** {d}"));
            }
            return Some(HoverContent { markdown: md, range: Some(s.name_range) });
        }
        for (item, r) in &s.items {
            if !inside(*r) {
                continue;
            }
            let def = sections::find(&s.name)?;
            if !matches!(def.ty, ValueType::Flag(_)) {
                return None;
            }
            let flag_name = item.split_once('=').map_or(item.as_str(), |(n, _)| n);
            let fr = flags::lookup(flag_name)?;
            let end = r.start + to32(flag_name.len());
            return Some(HoverContent {
                markdown: flags::doc_markdown(fr.flag),
                range: Some(TextRange::new(r.start, end.min(r.end))),
            });
        }
    }
    None
}
