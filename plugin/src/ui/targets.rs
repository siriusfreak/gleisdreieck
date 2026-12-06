//! `Views` (tree) and `Details` for the `targets` view (docs/DESIGN.md §4.6; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::details::Tab;
use openidea_plugin::views::{View, ViewEvent, Viewport};
use openidea_plugin::{Error, Invocation};

/// Expanded keys, filter (All|Runnable|Testable), per view.
#[derive(Debug, Clone, Default)]
pub struct TreeState {}

pub fn render(p: &mut Gleisdreieck, view: &str, viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
    Err(Error::NotFound(format!("view {view} (not implemented yet)")))
}

pub fn handle(p: &mut Gleisdreieck, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
    Ok(())
}

pub fn detail(p: &mut Gleisdreieck, view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
    Ok(Vec::new())
}
