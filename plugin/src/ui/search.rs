//! `SearchProvider` for the `targets` category (in-memory index; docs/DESIGN.md §4.6; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::search::SearchPage;
use openidea_plugin::{Error, Invocation};

pub fn search(
    p: &mut Gleisdreieck,
    category: &str,
    query: &str,
    limit: u32,
    ctx: &Invocation,
) -> Result<SearchPage, Error> {
    Err(Error::NotFound(format!("search category {category} (not implemented yet)")))
}
