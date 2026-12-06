//! Event router (docs/DESIGN.md §3.1, §3.6). The router [`route`] and the timer-id constants are FROZEN (WP0, changes
//! through the integrator); the handlers below the marker belong to 13c (activation, warm-up, adoption, per-root
//! ticks, settings, project close).
//!
//! `Timer("gd.tick.<h>"|"gd.warm")` → 13c; `Timer("gd.ra")` → `run::anything::on_timer`; `FilesChanged` →
//! `editor::on_files_changed` then 13c; `EditorFocused` → `ui::status::on_editor_focused`; `run-*` →
//! `run::launch::on_run_event`; settings-changed / ProjectClosed / project-tree-expanded → 13c.

use crate::state::Gleisdreieck;
use openidea_plugin::{Context, Error, Event, FilesChanged, Invocation};

/// Client-less warm-up timer (§3.6).
pub const WARM_TIMER: &str = "gd.warm";
/// Run Anything deferred start (§4.4.6).
pub const RA_TIMER: &str = "gd.ra";
/// Per-root engine tick: `gd.tick.<h>`, `<h>` = `gd_engine::persist::root_hash(root)` (§3.4).
pub const TICK_TIMER_PREFIX: &str = "gd.tick.";

/// Entry point of `Plugin::handle_events`.
pub fn route(p: &mut Gleisdreieck, events: &[Event], ctx: &Invocation) {
    adopt_invoking(p, ctx);
    for e in events {
        match e {
            Event::Timer(id) if id == WARM_TIMER => on_warm_timer(p, ctx),
            Event::Timer(id) if id == RA_TIMER => crate::run::anything::on_timer(p, ctx),
            Event::Timer(id) => {
                if let Some(h) = id.strip_prefix(TICK_TIMER_PREFIX) {
                    on_tick_timer(p, h, ctx);
                }
            }
            Event::FilesChanged(fc) => {
                crate::editor::on_files_changed(p, fc);
                on_files_changed(p, fc, ctx);
            }
            Event::EditorFocused(path) => crate::ui::status::on_editor_focused(p, path.as_deref(), ctx),
            Event::ProjectClosed(root) => on_project_closed(p, root, ctx),
            Event::Other { kind, data } => match kind.as_str() {
                "settings-changed" => on_settings_changed(p, data, ctx),
                "project-tree-expanded" => on_project_tree_expanded(p, data, ctx),
                k if k.starts_with("run-") => crate::run::launch::on_run_event(p, k, data, ctx),
                _ => {}
            },
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- 13c handlers (not frozen) ----------------------
#[allow(unused_variables)] // WP0 stubs: removed by 13c
mod handlers {
    use super::*;

    /// `activate(ctx)` (no window, 5 s budget): capabilities, global settings, subscriptions, console links,
    /// `schedule("gd.warm", 50)` — nothing else (§3.6).
    pub fn activate(p: &mut Gleisdreieck, ctx: &Context) -> Result<(), Error> {
        p.caps = crate::state::CapSet::from_capabilities(&ctx.capabilities);
        Ok(())
    }

    pub fn deactivate(p: &mut Gleisdreieck) {}

    /// Adoption of the invoking root (§3.6) and self-healing re-arm of its `gd.tick.<h>` (§3.4). Called by both
    /// routers before dispatching; view/detail/search handlers of 13b call it too.
    pub fn adopt_invoking(p: &mut Gleisdreieck, ctx: &Invocation) {}

    /// Warm-up step (≤ 200 ms, re-armed until done).
    pub fn on_warm_timer(p: &mut Gleisdreieck, ctx: &Invocation) {}

    /// Engine tick for the root with hash `h`.
    pub fn on_tick_timer(p: &mut Gleisdreieck, h: &str, ctx: &Invocation) {}

    pub fn on_files_changed(p: &mut Gleisdreieck, fc: &FilesChanged, ctx: &Invocation) {}

    pub fn on_project_closed(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {}

    pub fn on_settings_changed(p: &mut Gleisdreieck, data: &str, ctx: &Invocation) {}

    pub fn on_project_tree_expanded(p: &mut Gleisdreieck, data: &str, ctx: &Invocation) {}
}

pub use handlers::*;
