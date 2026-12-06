//! `SearchProvider` for the `targets` category (in-memory index; docs/DESIGN.md §4.6; 13b).
//!
//! `TargetIndex::search` (substring on label and short name, ranked) → items titled by the label with the rule kind
//! as description. The target is the BUILD location when the index knows it (file + 1-based line), else the
//! `jump-to-build` command with the label. 2 s budget, non-interactive, no host calls besides the invoking root.

use crate::run;
use crate::state::Gleisdreieck;
use openidea_plugin::search::{SearchItem, SearchPage, SearchTarget};
use openidea_plugin::{Error, Invocation, Location, Position, Range};

/// The category id (`[[contributes.searchCategories]]`).
pub const CATEGORY: &str = "targets";

pub fn search(
    p: &mut Gleisdreieck,
    category: &str,
    query: &str,
    limit: u32,
    ctx: &Invocation,
) -> Result<SearchPage, Error> {
    crate::events::adopt_invoking(p, ctx);
    if category != CATEGORY {
        return Err(Error::NotFound(format!("search category {category}")));
    }
    let Some(root) = run::ctx_or_only_root(p, ctx) else { return Ok(SearchPage::default()) };
    let Some(index) = run::index(p, &root) else { return Ok(SearchPage::default()) };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX).clamp(1, 1000);
    let hits = index.search(query, limit.saturating_add(1));
    let has_more = hits.len() > limit;
    let items = hits
        .into_iter()
        .take(limit)
        .map(|t| {
            let location = t.build_file.as_deref().and_then(|f| run::abs_in_root(p, &root, f)).map(|path| {
                let line = t.build_line.unwrap_or(1).saturating_sub(1);
                Location { path, range: Range::new(Position::new(line, 0), Position::new(line, 0)) }
            });
            let target = match location {
                Some(l) if t.build_line.is_some() => SearchTarget::Location(l),
                _ => SearchTarget::Command { id: "jump-to-build".to_string(), arg: Some(t.label.clone()) },
            };
            SearchItem { id: t.label.clone(), title: t.label.clone(), description: Some(t.kind.clone()), target }
        })
        .collect();
    Ok(SearchPage { items, has_more })
}

#[cfg(test)]
mod tests;
