//! Applies `gd_engine::Effect`s: notifications, window status items, badge, output, diagnostics, views, file notes
//! (docs/DESIGN.md §3.1; 13c). Window-only APIs are used only in window-bound calls (§3.4).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13c

use crate::state::Gleisdreieck;
use openidea_plugin::Invocation;

/// Applies the effects of one engine call for `root`.
pub fn apply(p: &mut Gleisdreieck, root: &str, effects: Vec<gd_engine::Effect>, ctx: &Invocation) {}
