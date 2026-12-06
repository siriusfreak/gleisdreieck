//! S9 helpers: the run-configuration export written with every index, the quick-sync persistence, and the onboarding
//! notifications after the first successful full sync (§4.1 step 5).

use crate::engine::job::JobCx;
use crate::persist::{self, names};
use crate::{Effect, HostIo, Level, Settings, UiAction};
use gd_core::BazelVersion;
use gd_index::TargetIndex;
use gd_projectview::ProjectView;

/// `meta.onboarding` flags (owned by the sync).
pub(crate) const FLAG_FIRST_SYNC: &str = "first-sync-notified";
/// See [`FLAG_FIRST_SYNC`].
pub(crate) const FLAG_FORMATTER_HINT: &str = "formatter-hint";

/// Generated paths that `gitignore-add` appends (§4.2.6); the onboarding action is offered when one is missing.
const GITIGNORE_MARKERS: [&str; 1] = [".bazelbsp"];

/// `runconfigs-<h>.json`: `gd_runtest::configs::export` over the index (Run-window UI flags, project-view flags,
/// `extraBazelFlags`, `v1/p/<h>/recent`; per-config BEP files in the data dir). The one implementation lives in
/// `crate::runconfigs` (WP11c), which also refreshes the file between syncs.
pub(crate) fn runconfigs_json(
    io: &mut dyn HostIo,
    h: &str,
    settings: &Settings,
    view: Option<&ProjectView>,
    index: &TargetIndex,
    version: Option<&BazelVersion>,
) -> String {
    crate::runconfigs::export_json(io, h, settings, view, index, version)
}

/// Writes `index-<h>.json` outside a snapshot commit (quick sync, §4.2.1 step 4). Errors are logged.
pub(crate) fn persist_index(cx: &mut JobCx<'_>, log: &mut Vec<String>) {
    let json = persist::index_to_json(&cx.state.index);
    if let Err(e) = cx.io.write_data(&names::index(cx.h), &json) {
        log.push(format!("cannot save the target index: {e}"));
    }
}

/// Writes `runconfigs-<h>.json` for the current index and emits `IndexChanged` + `RunConfigsChanged` (quick sync,
/// §4.2.1 step 4). Errors are logged.
pub(crate) fn persist_runconfigs(cx: &mut JobCx<'_>, log: &mut Vec<String>) {
    let version = cx.state.info.as_ref().and_then(|i| i.release.clone());
    let view = cx.state.view.as_ref().map(|v| &v.view);
    let rc = runconfigs_json(cx.io, cx.h, cx.settings, view, &cx.state.index, version.as_ref());
    if let Err(e) = cx.io.write_data(&names::runconfigs(cx.h), &rc) {
        log.push(format!("cannot save the run configurations: {e}"));
    }
    let root = cx.root.to_string();
    cx.emit(Effect::IndexChanged { root: root.clone() });
    cx.emit(Effect::RunConfigsChanged { root });
}

/// The notifications after the first successful full sync (§4.1 step 5), each once per project (`meta.onboarding`).
pub(crate) fn onboarding(cx: &mut JobCx<'_>, targets: usize) {
    if cx.meta.onboarding.get(FLAG_FIRST_SYNC).copied().unwrap_or(false) {
        return;
    }
    let mut actions = vec![UiAction::new("Apply recommended IDE settings", "apply-ide-settings")];
    let ignored = match cx.io.read_project_file(cx.root, ".gitignore") {
        Ok(text) => GITIGNORE_MARKERS.iter().all(|m| text.lines().any(|l| l.trim().trim_matches('/') == *m)),
        Err(_) => false,
    };
    if !ignored {
        actions.push(UiAction::new("Add generated files to .gitignore", "gitignore-add"));
    }
    actions.push(UiAction::new("Open project view", "open-project-view"));
    let n = crate::engine::group_thousands(u64::try_from(targets).unwrap_or(u64::MAX));
    cx.notify(
        Level::Info,
        &format!("Bazel sync finished: {n} targets"),
        "Targets, run configurations and language-server files are up to date.",
        actions,
    );
    cx.meta.onboarding.insert(FLAG_FIRST_SYNC.to_string(), true);
    if !cx.meta.onboarding.get(FLAG_FORMATTER_HINT).copied().unwrap_or(false) {
        cx.notify(
            Level::Info,
            "Format BUILD and .bzl files with buildifier",
            "Select \"Bazel (gleisdreieck)\" under Settings › Editor › Code Style › Formatter › Plugin Formatters \
             (or apply the recommended IDE settings) to format Starlark files with buildifier.",
            Vec::new(),
        );
        cx.meta.onboarding.insert(FLAG_FORMATTER_HINT.to_string(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeIo;

    #[test]
    fn runconfigs_of_an_index() {
        let mut io = FakeIo::new();
        let mut idx = TargetIndex::default();
        idx.targets.push(gd_index::TargetSummary::new("//t:unit_test", "sh_test", gd_index::IndexSource::Query));
        idx.finish();
        let json = runconfigs_json(&mut io, "h", &Settings::default(), None, &idx, None);
        let specs: Vec<gd_runtest::configs::ConfigSpec> = serde_json::from_str(&json).unwrap();
        assert!(specs.iter().any(|c| c.name.contains("//t:unit_test")), "{json}");
        assert!(specs.iter().all(|c| gd_runtest::ids::is_valid_id(&c.id)));
    }
}
