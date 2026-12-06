//! `start_run` helpers (ad-hoc vs per-target config) and pending-run bookkeeping; `run-started`, `run-exited`,
//! `run-output` events (docs/DESIGN.md §4.4.3, §3.6; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::Invocation;

/// op-id ↔ (root, labels, filter, bep path), Run Anything line.
#[derive(Debug, Clone, Default)]
pub struct Pending {}

/// `kind` = `run-started` | `run-exited` | `run-output`; `data` = the event JSON.
pub fn on_run_event(p: &mut Gleisdreieck, kind: &str, data: &str, ctx: &Invocation) {}
