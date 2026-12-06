//! Document-indexer edges (docs/DESIGN.md §4.7.6): O(file), keys derived only from the file's own label
//! ([`World::file_label`]) and its label strings; no other file is read and the repository mapping is not used.
//!
//! Keys: `@@<repo>//<pkg>:<name>` (main repository `@@//pkg:name`); labels with an apparent repository (`@x//…`) are
//! keyed by that apparent name (best effort). `.bzl` symbols: `<file key>#<symbol>`.

use crate::scope::{Analysis, BindKind};
use crate::util;
use crate::{IndexEdges, World};
use gd_core::TextRange;
use gd_label::{Label, PackageSpec, Repo, TargetSpec};
use gd_starlark_syntax::ast::Expr;
use gd_starlark_syntax::{FileKind, Parse, query};

/// The host accepts at most 4 096 anchors per document (research note §16.3).
const MAX_EDGES: usize = 4096;

struct Own {
    /// `@@repo` (or `@@` for the main repository).
    repo: String,
    package: String,
}

/// `(key, range of the target-name part)` of a label string, relative to the file's own package.
fn label_key(own: &Own, value: &str, content: TextRange) -> Option<(String, TextRange)> {
    if value.is_empty() || value.chars().any(char::is_whitespace) || value.len() as u64 != u64::from(content.len()) {
        return None;
    }
    let label: Label = gd_label::parse(value).ok()?;
    if label.is_wildcard() {
        return None;
    }
    let name = label.target_name()?.to_string();
    if name.is_empty() {
        return None;
    }
    let repo = match &label.repo {
        // Only `//x` stays in the repository of the file; an explicit `@//x` / `@@//x` (also `Repo::Main` after
        // parsing) is the main repository (Bazel semantics, gd-label docs).
        Some(Repo::Main) if value.starts_with('@') => "@@".to_string(),
        None | Some(Repo::Main) => own.repo.clone(),
        Some(Repo::Canonical(c)) => format!("@@{c}"),
        Some(Repo::Apparent(a)) => format!("@{a}"),
    };
    let package = match (&label.repo, &label.package) {
        (None, PackageSpec::Exact(segs)) if segs.is_empty() => own.package.clone(),
        (None, PackageSpec::Exact(segs)) => {
            // `sub/file.txt` (implicit, relative): a file below the package; `sub:x`: a sub-package.
            if label.target == TargetSpec::Implicit {
                own.package.clone()
            } else if own.package.is_empty() {
                segs.join("/")
            } else {
                format!("{}/{}", own.package, segs.join("/"))
            }
        }
        (_, p) => p.segments().join("/"),
    };
    let name = if label.repo.is_none() && label.target == TargetSpec::Implicit {
        // A relative path names a file of this package.
        value.to_string()
    } else {
        name
    };
    let key = format!("{repo}//{package}:{name}");
    let name_len = crate::scope::ix(if label.repo.is_none() && label.target == TargetSpec::Implicit {
        value.len()
    } else {
        value.rsplit([':', '/']).next().map_or(0, str::len)
    });
    let range = TextRange::new(content.end.saturating_sub(name_len), content.end);
    Some((key, range))
}

pub(crate) fn index_edges(p: &Parse, a: &Analysis, w: &dyn World) -> IndexEdges {
    let mut out = IndexEdges::default();
    let Some(file_key) = w.file_label(w.file_path()) else { return out };
    let Some((pkg_part, _)) = file_key.rsplit_once(':') else { return out };
    let Some((repo, package)) = pkg_part.split_once("//") else { return out };
    let own = Own { repo: repo.to_string(), package: package.to_string() };
    let kind = a.file_kind();

    // Definitions.
    if kind == FileKind::Build {
        for rc in query::top_level_calls(&p.file) {
            if let Some(n) = rc.name
                && !n.value.is_empty()
            {
                out.definitions.push((format!("{pkg_part}:{}", n.value), n.content_range));
            }
        }
    }
    if kind == FileKind::Extension {
        out.definitions.push((file_key.clone(), TextRange::empty(0)));
        if let Some(root) = a.scopes.first() {
            let mut syms: Vec<(String, TextRange)> = root
                .by_name
                .iter()
                .filter_map(|(name, ids)| {
                    let b = ids.iter().filter_map(|&id| a.binding(id)).find(|b| {
                        matches!(b.kind, BindKind::Def | BindKind::Assign | BindKind::TypeDecl | BindKind::TypeAlias)
                            && b.top_level
                    })?;
                    Some((format!("{file_key}#{name}"), b.range))
                })
                .collect();
            syms.sort_by_key(|(_, r)| r.start);
            out.definitions.extend(syms);
        }
    }

    // References: load modules and symbols.
    for l in &a.loads {
        let Some((module, _, content)) = &l.module else { continue };
        let Some((mkey, mrange)) = label_key(&own, module, *content) else { continue };
        out.references.push((mkey.clone(), mrange));
        for s in &l.symbols {
            if s.name.is_empty() {
                continue;
            }
            let key = format!("{mkey}#{}", s.name);
            out.references.push((key.clone(), s.name_content));
            if let Some(b) = s.binding {
                for r in a.reads_of(b) {
                    out.references.push((key.clone(), r.range));
                }
            }
        }
    }
    // References: label-position strings (outside `name = …`, visibility and load statements).
    let names: Vec<TextRange> =
        query::top_level_calls(&p.file).iter().filter_map(|c| c.name).map(|n| n.range).collect();
    let names: std::collections::HashSet<TextRange> = names.into_iter().collect();
    let mut strings = Vec::new();
    util::for_each_expr(&p.file, &mut |e| {
        if let Expr::Str(s) = e {
            strings.push(s);
        }
    });
    // One pass for the argument contexts (a `string_at` per literal would be quadratic in the file size).
    let contexts = util::arg_string_contexts(&p.file);
    for s in strings {
        if out.references.len() >= MAX_EDGES {
            break;
        }
        if names.contains(&s.range) {
            continue;
        }
        let ctx = contexts.get(&s.range);
        if ctx.is_some_and(crate::nav::is_name_or_visibility) {
            continue;
        }
        // Plain relative names count as labels only as call arguments (or list elements of arguments).
        let looks_like_label =
            s.value.starts_with("//") || s.value.starts_with('@') || s.value.starts_with(':') || ctx.is_some();
        if !looks_like_label {
            continue;
        }
        if let Some(e) = label_key(&own, &s.value, s.content_range) {
            out.references.push(e);
        }
    }
    out.definitions.truncate(MAX_EDGES);
    out.references.truncate(MAX_EDGES);
    out.references.sort_by_key(|(_, r)| r.start);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn explicit_main_repository_labels_key_to_the_main_repository() {
        let own = Own { repo: "@@rules_x+".to_string(), package: "lib".to_string() };
        let key = |v: &str| label_key(&own, v, TextRange::new(1, 1 + crate::scope::ix(v.len()))).unwrap().0;
        assert_eq!(key("//a:b"), "@@rules_x+//a:b");
        assert_eq!(key(":b"), "@@rules_x+//lib:b");
        assert_eq!(key("@//a:b"), "@@//a:b");
        assert_eq!(key("@@//a:b"), "@@//a:b");
        assert_eq!(key("@@other+//a:b"), "@@other+//a:b");
        assert_eq!(key("@dep//a:b"), "@dep//a:b");
    }
}
