//! S9 helpers: the run-configuration export written with every index, the quick-sync persistence, and the onboarding
//! notifications after the first successful full sync (§4.1 step 5).

use crate::engine::job::JobCx;
use crate::model_write::DOT_CLASSPATH;
use crate::persist::{self, names};
use crate::{Effect, HostIo, IoError, Level, Settings, UiAction};
use gd_core::BazelVersion;
use gd_index::TargetIndex;
use gd_projectview::ProjectView;

/// `meta.onboarding` flags (owned by the sync).
pub(crate) const FLAG_FIRST_SYNC: &str = "first-sync-notified";
/// See [`FLAG_FIRST_SYNC`].
pub(crate) const FLAG_FORMATTER_HINT: &str = "formatter-hint";

/// The `.gitignore` entries `gitignore-add` adds (§4.2.6, only what this plugin generated): `/.bazelbsp/` when it
/// exists (the aspect and the Go packages driver script), `/bazel-ide-out/` once `.classpath` was written,
/// `/workspace.json` once it was written (kotlin-lsp watches it itself, so ignoring it costs no reloads) and
/// `/.openidea/settings.toml` once it points `GOPACKAGESDRIVER` at our script (an absolute, per-machine path). The language-server files themselves are not ignored
/// (the IDE stops delivering changes of ignored files, so jdtls / pyright would not reload them).
///
/// `model_write::ModelJob::gitignore` adds exactly these, so the onboarding action is offered exactly when that job
/// would add something.
pub(crate) fn gitignore_entries(cx: &mut JobCx<'_>) -> Vec<&'static str> {
    let mut entries: Vec<&'static str> = Vec::new();
    if matches!(cx.io.project_exists(cx.root, gd_sync::aspect::DIR_NAME), Ok(true)) {
        entries.push("/.bazelbsp/");
    }
    if cx.meta.written.contains_key(DOT_CLASSPATH) {
        entries.push("/bazel-ide-out/");
    }
    // kotlin-lsp watches workspace.json itself (no client file events needed); it holds per-machine paths.
    if cx.meta.written.contains_key(crate::model_write::WORKSPACE_JSON) {
        entries.push(gd_model_writers::kotlin_lsp::GITIGNORE_ENTRY);
    }
    // A22: settings that carry this machine's absolute packages-driver path.
    let settings = cx.io.read_project_file(cx.root, crate::model_write::SETTINGS_TOML).ok();
    if gd_model_writers::go::settings_need_gitignore(settings.as_deref()) {
        entries.push(gd_model_writers::go::SETTINGS_GITIGNORE_ENTRY);
    }
    entries
}

/// Whether `gitignore-add` would change `.gitignore` (an entry of [`gitignore_entries`] is missing). An unreadable
/// `.gitignore` counts as missing entries.
fn gitignore_incomplete(cx: &mut JobCx<'_>) -> bool {
    let entries = gitignore_entries(cx);
    match cx.io.read_project_file(cx.root, ".gitignore") {
        Ok(text) => gd_model_writers::gitignore_patch(Some(&text), &entries).is_some(),
        Err(IoError::NotFound(_)) => gd_model_writers::gitignore_patch(None, &entries).is_some(),
        Err(_) => !entries.is_empty(),
    }
}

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

/// Writes the index parts outside a snapshot commit (quick sync, §4.2.1 step 4). Errors are logged. They go to the
/// file set the committed meta does not use ([`persist::Meta::next_slot`]; the next commit rewrites it), so the
/// committed snapshot's index and part count stay consistent; without a committed snapshot that is file set 0
/// (`index-<h>.json`).
pub(crate) fn persist_index(cx: &mut JobCx<'_>, log: &mut Vec<String>) {
    let slot = cx.meta.next_slot();
    if let Err(e) = persist::write_index_parts(cx.io, cx.h, slot, &cx.state.index) {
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
/// Runs after S10, so that the language-server files just written count for the `.gitignore` action. Returns whether
/// `meta.onboarding` changed (the caller saves the meta).
pub(crate) fn onboarding(cx: &mut JobCx<'_>, targets: usize) -> bool {
    if cx.meta.onboarding.get(FLAG_FIRST_SYNC).copied().unwrap_or(false) {
        return false;
    }
    let mut actions = vec![UiAction::new("Apply recommended IDE settings", "apply-ide-settings")];
    if gitignore_incomplete(cx) {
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
    true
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
