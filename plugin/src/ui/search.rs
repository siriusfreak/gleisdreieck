//! `SearchProvider` for the `targets` category (docs/DESIGN.md §4.6; 13b; v3: docs/DESIGN-v3-daemon.md §6.6, WP26).
//!
//! `IndexQuery::search` (substring on label and short name, the v2.1 ranking in both modes) → items titled by the
//! label with the rule kind as description. The target is the BUILD location when the index knows it (file + 1-based
//! line), else the `jump-to-build` command with the label. 2 s host budget including queueing, non-interactive.
//! Daemon mode: one `target.search` RPC (Search class, read ≤ 300 ms, limit ≤ 200); the client cancels its previous
//! search when a new one starts (S-19); a reply that does not arrive in time gives an empty page.

use crate::daemon::backend::with_index;
use crate::daemon::conn::meter;
use crate::run;
use crate::run::launch::remote;
use crate::state::Gleisdreieck;
use gd_index::{PageReq, SearchFilter};
use gd_proto::CallClass;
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
    let _m = meter::enter("search");
    // The host asks for 1–200 (fallback: up to 1 000 as in v2.1; the daemon caps at 200).
    let limit = u32::try_from(usize::try_from(limit).unwrap_or(usize::MAX).clamp(1, 1000)).unwrap_or(1000);
    let page = with_index(p, &root, CallClass::Search, |q| {
        q.search(query, &SearchFilter::default(), &PageReq::first(limit)).ready()
    });
    let Some(page) = page else { return Ok(SearchPage::default()) };
    let has_more = page.next.is_some();
    let items = page
        .items
        .into_iter()
        .take(limit as usize)
        .map(|h| {
            let t = h.target;
            let location = t.build_file.as_deref().and_then(|f| remote::abs_in_root(p, &root, f)).map(|path| {
                let line = t.line.unwrap_or(1).saturating_sub(1);
                Location { path, range: Range::new(Position::new(line, 0), Position::new(line, 0)) }
            });
            let target = match location {
                Some(l) if t.line.is_some() => SearchTarget::Location(l),
                _ => SearchTarget::Command { id: "jump-to-build".to_string(), arg: Some(t.label.clone()) },
            };
            SearchItem { id: t.label.clone(), title: t.label.clone(), description: Some(t.kind.clone()), target }
        })
        .collect();
    Ok(SearchPage { items, has_more })
}

#[cfg(test)]
mod tests;
