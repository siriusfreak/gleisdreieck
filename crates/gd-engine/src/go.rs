//! rules_go's packages driver after a sync (docs/DESIGN.md A22; `gd_model_writers::go`): keeps an existing
//! `.bazelbsp/gopackagesdriver.sh` in step with rules_go's repository name and `bazel_binary`, and shows the
//! "Configure Go" notification once per project while `GOPACKAGESDRIVER` is not configured. "Configure Go" itself
//! runs in the plugin ([`crate::Engine::go_configure_plan`]; the engine cannot set file modes).

use crate::engine::job::JobCx;
use crate::model_write::SETTINGS_TOML;
use crate::{Level, UiAction};
use gd_model_writers::go::{self, GoSetup};
use gd_sync::model::GoDriver;

/// The plugin command of the "Configure Go" button.
pub(crate) const CMD_CONFIGURE: &str = "go-configure";
/// `notify_once` key of the "make it executable" hint after the sync recreated the script.
const ONCE_CHMOD: &str = "go-driver-chmod";

/// A project file's text; `None` when absent or unreadable.
fn read(cx: &mut JobCx<'_>, rel: &str) -> Option<String> {
    cx.io.read_project_file(cx.root, rel).ok()
}

/// Runs after S10 with the committed model's driver: returns log lines and whether `meta.onboarding` changed (the
/// caller saves the meta).
pub(crate) fn after_sync(cx: &mut JobCx<'_>, driver: Option<&GoDriver>) -> (Vec<String>, bool) {
    let mut log = Vec::new();
    let Some(d) = driver else { return (log, false) };
    let settings = read(cx, SETTINGS_TOML);
    let configured = go::configured_driver(settings.as_deref());
    if cx.io.has_capability("project.write") {
        let current = match cx.io.read_project_file(cx.root, go::DRIVER_REL) {
            Ok(t) => Some(Some(t)),
            Err(crate::IoError::NotFound(_)) => Some(None),
            Err(_) => None,
        };
        if let Some(current) = current
            && let Some(text) = go::script_update(Some(d), configured.as_deref(), current.as_deref())
        {
            match cx.io.write_project_file(cx.root, go::DRIVER_REL, &text) {
                Ok(()) => {
                    log.push(format!("Go packages driver updated: {} (@{})", go::DRIVER_REL, d.rules_go));
                    // The host keeps the mode of a file it replaces, but a new file is not executable.
                    if current.is_none() {
                        cx.notify_once(
                            ONCE_CHMOD,
                            Level::Warning,
                            "Make the Go packages driver executable",
                            &format!(
                                "The sync recreated {}, which gopls runs. \"Configure Go\" makes it executable, or \
                                 run: {}",
                                go::DRIVER_REL,
                                go::chmod_hint(cx.root)
                            ),
                            vec![UiAction::new("Configure Go", CMD_CONFIGURE)],
                        );
                    }
                }
                Err(e) => log.push(format!("cannot write {}: {e}", go::DRIVER_REL)),
            }
        }
    }
    let prompted = cx.meta.onboarding.get(go::FLAG_PROMPTED).copied().unwrap_or(false);
    match go::go_setup(true, configured.as_deref(), prompted) {
        GoSetup::Prompt => {
            cx.notify(
                Level::Info,
                go::PROMPT_TITLE,
                go::PROMPT_BODY,
                vec![UiAction::new("Configure Go", CMD_CONFIGURE)],
            );
            cx.meta.onboarding.insert(go::FLAG_PROMPTED.to_string(), true);
            (log, true)
        }
        GoSetup::NoGo | GoSetup::Configured | GoSetup::Dismissed => (log, false),
    }
}

#[cfg(test)]
mod tests;
