//! "Configure Go" (command `go-configure`, docs/DESIGN.md A22): rules_go's packages driver for gopls.
//!
//! - Daemon mode: `model.configure_go`; the daemon writes `.bazelbsp/gopackagesdriver.sh` with mode 0755 and the Go
//!   part of `.openidea/settings.toml`.
//! - In-IDE engine: [`gd_engine::Engine::go_configure_plan`] gives the script and the settings patch; the plugin writes
//!   both (`project.write`) and makes the script executable with the optional capability `process:/bin/chmod` (run
//!   in the project root: `chmod 755 .bazelbsp/gopackagesdriver.sh`). Without that grant the notification carries the
//!   one-line terminal command instead.
//!
//! Either way the user then reopens the project: OpenIDEA reads `.openidea/settings.toml` only when a project opens
//! (no action a plugin may run reopens it), so the notification says so.

use crate::effects::notify;
use crate::hostio::SdkHostIo;
use crate::state::Gleisdreieck;
use gd_engine::gd_model_writers::go;
use gd_engine::{GoPlan, GoPlanError, HostIo, Level, UiAction};
use openidea_plugin::{Error, Invocation, host};

/// The command id.
pub const CMD: &str = "go-configure";
/// The capability of [`go::CHMOD_PROGRAM`].
pub const CHMOD_CAP: &str = "process:/bin/chmod";
/// The project settings file.
const SETTINGS_TOML: &str = ".openidea/settings.toml";
/// Title of the result notification.
pub const DONE_TITLE: &str = "Go packages driver configured";

/// How the script was made executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chmod {
    /// `chmod 755` ran and succeeded.
    Done,
    /// `process:/bin/chmod` is not granted.
    NotGranted,
    /// `chmod` failed (message).
    Failed(String),
}

/// Runs `chmod 755 .bazelbsp/gopackagesdriver.sh` in the project root (needs [`CHMOD_CAP`]).
pub fn make_executable(p: &Gleisdreieck, ctx: &Invocation, root: &str) -> Chmod {
    if !p.caps.has(CHMOD_CAP) {
        return Chmod::NotGranted;
    }
    let Some(project) = host::project_of(root).or_else(|| ctx.project()) else {
        return Chmod::Failed("the project is not open".into());
    };
    match project.run_process(go::CHMOD_PROGRAM, &go::chmod_args(), None) {
        Ok(out) if out.status == Some(0) => Chmod::Done,
        Ok(out) => Chmod::Failed(format!("chmod exited with {:?}: {}", out.status, out.stderr.trim())),
        Err(Error::Denied(m)) => {
            crate::hostio::note_refusal(root, &Error::Denied(m.clone()));
            Chmod::Failed(m)
        }
        Err(e) => Chmod::Failed(e.to_string()),
    }
}

/// The notification text about the script's mode; empty when it is executable.
pub fn chmod_note(chmod: &Chmod, root: &str) -> String {
    match chmod {
        Chmod::Done => String::new(),
        Chmod::NotGranted => format!(
            " Make it executable first (or grant \"Run /bin/chmod\" to the Bazel plugin and run Configure Go again): \
             {}",
            go::chmod_hint(root)
        ),
        Chmod::Failed(e) => format!(" It could not be made executable ({e}); run: {}", go::chmod_hint(root)),
    }
}

/// Writes the script of `plan` (when it differs) and makes it executable. Errors are user-facing.
pub fn write_script(p: &Gleisdreieck, ctx: &Invocation, root: &str, plan: &GoPlan) -> Result<Chmod, String> {
    let mut io = SdkHostIo::new(&p.caps);
    if plan.current_script.as_deref() != Some(plan.script.as_str()) {
        io.write_project_file(root, go::DRIVER_REL, &plan.script)
            .map_err(|e| format!("Writing {}: {e}", go::DRIVER_REL))?;
    }
    Ok(make_executable(p, ctx, root))
}

fn grant_write() {
    notify(
        None,
        true,
        Level::Warning,
        "Configure Go: permission needed",
        "Grant 'project.write' to let the Bazel plugin write .bazelbsp/gopackagesdriver.sh and \
         .openidea/settings.toml.",
        &[UiAction::new("Grant access", "open-permissions")],
    );
}

/// `go-configure`.
pub fn configure(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<Option<String>, Error> {
    if crate::daemon::is_daemon(p, root) {
        return crate::daemon::commands::configure_go(p, ctx, root);
    }
    if !p.caps.has("project.write") {
        grant_write();
        return Ok(None);
    }
    let mut io = SdkHostIo::new(&p.caps);
    let plan = match p.engine.go_configure_plan(&mut io, root) {
        Ok(plan) => plan,
        Err(e) => {
            let actions = match e {
                GoPlanError::NoSync => vec![UiAction::new("Sync", "sync")],
                _ => Vec::new(),
            };
            let level = if matches!(e, GoPlanError::Settings(_)) { Level::Error } else { Level::Info };
            notify(Some(root), true, level, "Go packages driver not configured", &e.to_string(), &actions);
            return Ok(None);
        }
    };
    let chmod = match write_script(p, ctx, root, &plan) {
        Ok(c) => c,
        Err(e) => {
            notify(Some(root), true, Level::Error, "Go packages driver not configured", &e, &[]);
            return Ok(None);
        }
    };
    if plan.settings_existing.as_deref() != Some(plan.settings.as_str())
        && let Err(e) = io.write_project_file(root, SETTINGS_TOML, &plan.settings)
    {
        notify(
            Some(root),
            true,
            Level::Error,
            "Go packages driver not configured",
            &format!("Writing {}: {e}", SETTINGS_TOML),
            &[],
        );
        return Ok(None);
    }
    let mut body = format!("Wrote {}", go::DRIVER_REL);
    match plan.configured.as_deref() {
        Some(v) if !go::is_our_driver(v) => {
            body.push_str(&format!(". Your own GOPACKAGESDRIVER ({v}) in {} is kept", SETTINGS_TOML))
        }
        _ => body.push_str(&format!(" and set GOPACKAGESDRIVER in {}", SETTINGS_TOML)),
    }
    body.push('.');
    body.push_str(&chmod_note(&chmod, root));
    body.push(' ');
    body.push_str(go::REOPEN_HINT);
    let (level, actions) = match chmod {
        Chmod::Done => (Level::Info, Vec::new()),
        _ => (Level::Warning, vec![UiAction::new("Grant permissions", "open-permissions")]),
    };
    notify(Some(root), true, level, DONE_TITLE, &body, &actions);
    Ok(Some(go::DRIVER_REL.to_string()))
}

#[cfg(test)]
mod tests;
