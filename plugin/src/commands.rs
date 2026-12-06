//! Command router (docs/DESIGN.md §3.1). The routing table ([`route`], [`owner`]) is FROZEN (WP0, changes through the
//! integrator); the handlers below the marker belong to 13c (sync*, build*, write-model, …).
//!
//! `run.*|gutter|save-run-config|test-*|run-*|target-actions` → `run::commands`;
//! `view.*|status-menu|copy-label|jump-to-build|open-label` → `ui::commands`;
//! `pv-*|new-package` → `editor::run_command`; everything else → [`core`] (13c).

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

/// Which package handles a command id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// 13b `run::commands`.
    Run,
    /// 13b `ui::commands`.
    Ui,
    /// 13a `editor::run_command`.
    Editor,
    /// 13c [`core`].
    Core,
}

/// The prefix routing table.
pub fn owner(id: &str) -> Owner {
    if id.starts_with("run.")
        || id.starts_with("test-")
        || id.starts_with("run-")
        || matches!(id, "gutter" | "save-run-config" | "target-actions")
    {
        Owner::Run
    } else if id.starts_with("view.") || matches!(id, "status-menu" | "copy-label" | "jump-to-build" | "open-label") {
        Owner::Ui
    } else if id.starts_with("pv-") || id == "new-package" {
        Owner::Editor
    } else {
        Owner::Core
    }
}

/// Entry point of `Plugin::run_command`: adoption hook (13c), then the owner's handler.
pub fn route(p: &mut Gleisdreieck, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    crate::events::adopt_invoking(p, ctx);
    match owner(id) {
        Owner::Run => crate::run::commands::run_command(p, id, ctx, arg),
        Owner::Ui => crate::ui::commands::run_command(p, id, ctx, arg),
        Owner::Editor => crate::editor::run_command(p, id, ctx, arg),
        Owner::Core => core(p, id, ctx, arg),
    }
}

// ---------------------------------------------------------------- 13c handlers (not frozen) ----------------------

/// sync, sync-build, sync-quick, sync-path, sync-cancel, build-*, open-project-view, load-project-view, write-model,
/// apply-ide-settings, gitignore-add, show-log, open-permissions, open-settings.
#[allow(unused_variables)] // WP0 stub: removed by 13c
pub fn core(p: &mut Gleisdreieck, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    Err(Error::NotFound(format!("command {id} (not implemented yet)")))
}

#[cfg(test)]
mod tests {
    use super::{Owner, owner};

    /// Every command of plugin.toml §3.8 has exactly the owner the routing table of §3.1 assigns.
    #[test]
    fn routing_table() {
        let cases = [
            ("sync", Owner::Core),
            ("sync-build", Owner::Core),
            ("sync-quick", Owner::Core),
            ("sync-path", Owner::Core),
            ("sync-cancel", Owner::Core),
            ("build-target", Owner::Core),
            ("build-file", Owner::Core),
            ("build-path", Owner::Core),
            ("build-all", Owner::Core),
            ("test-target", Owner::Run),
            ("test-path", Owner::Run),
            ("run-target", Owner::Run),
            ("target-actions", Owner::Run),
            ("gutter", Owner::Run),
            ("copy-label", Owner::Ui),
            ("jump-to-build", Owner::Ui),
            ("open-label", Owner::Ui),
            ("open-project-view", Owner::Core),
            ("load-project-view", Owner::Core),
            ("pv-add-dir", Owner::Editor),
            ("pv-exclude-dir", Owner::Editor),
            ("new-package", Owner::Editor),
            ("save-run-config", Owner::Run),
            ("write-model", Owner::Core),
            ("apply-ide-settings", Owner::Core),
            ("gitignore-add", Owner::Core),
            ("show-log", Owner::Core),
            ("open-permissions", Owner::Core),
            ("open-settings", Owner::Core),
            ("run.prepare", Owner::Run),
            ("status-menu", Owner::Ui),
            ("view.refresh", Owner::Ui),
        ];
        for (id, expected) in cases {
            assert_eq!(owner(id), expected, "{id}");
        }
    }
}
