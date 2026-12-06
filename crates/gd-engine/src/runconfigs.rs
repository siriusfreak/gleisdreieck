//! `runconfigs-<h>.json` outside a sync (docs/DESIGN.md §3.5, §4.4.1; WP11c): the exported run configurations depend
//! on settings (`extraBazelFlags`, `testOutput`, `maxRunConfigurations`), the MRU list and the project view, not only
//! on the index. A sync writes the file with every index (WP11b); this module regenerates it when those inputs change
//! between syncs — on [`crate::Engine::refresh_run_configs`] (the plugin calls it after `settings-changed` and after
//! updating the MRU list) and automatically when the engine notices changed settings at an idle tick
//! (`changes::after_tick`). The file is rewritten only when its content changes, and only then is
//! `RunConfigsChanged` emitted.

use crate::persist::{Meta, keys, names};
use crate::{Effect, Engine, HostIo, ProjectState, Settings, Tick};
use gd_core::BazelVersion;
use gd_index::TargetIndex;
use gd_projectview::ProjectView;
use gd_runtest::argv::TestOutput;
use gd_runtest::configs::{self, Prefs};

/// Recently used labels (`v1/p/<h>/recent`, written by the plugin): a JSON array of strings, or one per line.
fn recent(io: &mut dyn HostIo, h: &str) -> Vec<String> {
    let Some(text) = io.storage_get(&keys::recent(h)) else { return Vec::new() };
    match serde_json::from_str::<Vec<String>>(&text) {
        Ok(v) => v,
        Err(_) => text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
    }
}

/// The export (`gd_runtest::configs::export`) of a project as JSON: Run-window UI flags, project-view flags,
/// `extraBazelFlags`, the MRU list, per-config BEP files in the data dir (used by the sync's S9 and by [`refresh`]).
pub(crate) fn export_json(
    io: &mut dyn HostIo,
    h: &str,
    settings: &Settings,
    view: Option<&ProjectView>,
    index: &TargetIndex,
    version: Option<&BazelVersion>,
) -> String {
    let default_view = ProjectView::default();
    let view = view.unwrap_or(&default_view);
    let common = gd_bazel_cli::Common {
        tool_tag: String::new(),
        color: true,
        build_flags: view.build_flags.clone(),
        sync_flags: view.sync_flags.clone(),
        debug_flags: view.debug_flags.clone(),
        user_flags: settings.extra_flags.clone(),
    };
    let prefs = Prefs {
        max: settings.max_run_configs,
        recent: recent(io, h),
        bep_dir: io.data_dir().unwrap_or_default(),
        test_output: TestOutput::parse(&settings.test_output).unwrap_or(TestOutput::All),
        version: version.cloned(),
    };
    let specs = configs::export(index, &common, &prefs);
    serde_json::to_string(&specs).unwrap_or_else(|_| "[]".to_string())
}

/// Fingerprint of the settings the export depends on.
pub(crate) fn settings_fingerprint(s: &Settings) -> u64 {
    let key =
        format!("{}\u{0}{}\u{0}{}\u{0}{}", s.extra_flags.join("\u{1}"), s.test_output, s.max_run_configs, s.program);
    gd_core::fnv1a64(key.as_bytes())
}

/// Rewrites `runconfigs-<h>.json` when its content differs; returns whether it changed. Projects without targets are
/// skipped (nothing was exported for them yet). Write errors are reported as `Err`.
///
/// The inputs match the sync's export even before this session ran a job: the project view is loaded read-only when
/// the session has none, and the Bazel release falls back to the one recorded by the last sync (`meta`), so
/// project-view flags and the version-gated `--remote_download_regex` flags are not dropped after a restart.
pub(crate) fn refresh(
    io: &mut dyn HostIo,
    root: &str,
    settings: &Settings,
    state: &ProjectState,
    meta: &Meta,
) -> Result<bool, String> {
    if state.index.targets.is_empty() {
        return Ok(false);
    }
    let h = crate::persist::root_hash(root);
    let loaded = match &state.view {
        Some(_) => None,
        None => crate::build::load_view(io, root, &h, settings),
    };
    let view = state.view.as_ref().or(loaded.as_ref()).map(|v| &v.view);
    let version = state
        .info
        .as_ref()
        .and_then(|i| i.release.clone())
        .or_else(|| meta.bazel_release.as_deref().and_then(BazelVersion::parse));
    let json = export_json(io, &h, settings, view, &state.index, version.as_ref());
    let name = names::runconfigs(&h);
    if io.read_data(&name).ok().flatten().as_deref() == Some(json.as_str()) {
        return Ok(false);
    }
    io.write_data(&name, &json).map_err(|e| format!("cannot save the run configurations: {e}"))?;
    Ok(true)
}

impl Engine {
    /// Regenerates `runconfigs-<h>.json` from the in-memory index with the given settings, the MRU list and the
    /// project view, e.g. after `settings-changed` or an MRU update. Spawn-free; skipped while a job of the root runs
    /// (the job's own export follows). `RunConfigsChanged` only when the file changed.
    pub fn refresh_run_configs(&self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick {
        let Some(state) = self.project(root) else { return Tick::default() };
        if self.busy(root) {
            return Tick::default();
        }
        let meta = Meta::load(io, root).unwrap_or_else(|| Meta::new(root));
        let effects = match refresh(io, root, s, state, &meta) {
            Ok(true) => vec![Effect::RunConfigsChanged { root: root.to_string() }],
            Ok(false) => Vec::new(),
            Err(e) => vec![Effect::Output {
                channel: crate::engine::job::CHANNEL_BAZEL,
                text: format!("[gleisdreieck] {e}\n"),
            }],
        };
        Tick { effects, next_tick_ms: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FAKE_DATA, FakeIo};
    use gd_index::{IndexSource, TargetSummary};

    const ROOT: &str = "/w";

    fn state() -> ProjectState {
        let mut st = ProjectState::new(ROOT);
        let mut idx = TargetIndex::default();
        idx.targets.push(TargetSummary::new("//t:unit_test", "sh_test", IndexSource::Query));
        idx.targets.push(TargetSummary::new("//b:tool", "sh_binary", IndexSource::Query));
        idx.finish();
        st.index = idx;
        st
    }

    fn configs_of(json: &str) -> Vec<configs::ConfigSpec> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn export_uses_settings_view_and_recent() {
        let mut io = FakeIo::new();
        let h = crate::persist::root_hash(ROOT);
        let s =
            Settings { extra_flags: vec!["--config=ci".into()], test_output: "errors".into(), ..Settings::default() };
        let mut st = state();
        let view = ProjectView { build_flags: vec!["--copt=-O1".into()], ..ProjectView::default() };
        st.view = Some(gd_projectview::LoadedView { view, files: Vec::new(), problems: Vec::new() });
        io.storage_set(&keys::recent(&h), r#"["//b:tool"]"#).unwrap();
        let v = st.view.as_ref().map(|v| &v.view);
        let specs = configs_of(&export_json(&mut io, &h, &s, v, &st.index, None));
        let test = specs.iter().find(|c| c.name == "test //t:unit_test").unwrap();
        assert!(test.args.contains(&"--test_output=errors".to_string()), "{:?}", test.args);
        assert!(test.args.contains(&"--config=ci".to_string()));
        assert!(test.args.contains(&"--copt=-O1".to_string()));
        assert!(test.args.iter().any(|a| a.starts_with(&format!("--build_event_json_file={FAKE_DATA}/bep-run-"))));
        // MRU first after the ad-hoc entries.
        let first_target = specs.iter().position(|c| !c.id.starts_with("bz-adhoc-")).unwrap();
        assert_eq!(specs[first_target].name, "run //b:tool");
        assert!(specs.iter().all(|c| gd_runtest::ids::is_valid_id(&c.id)));
    }

    #[test]
    fn recent_accepts_json_and_lines() {
        let mut io = FakeIo::new();
        assert!(recent(&mut io, "h").is_empty());
        io.storage_set(&keys::recent("h"), "//a:b\n\n//x:y\n").unwrap();
        assert_eq!(recent(&mut io, "h"), vec!["//a:b", "//x:y"]);
    }

    #[test]
    fn refresh_writes_only_on_change() {
        let mut io = FakeIo::new();
        let st = state();
        let mut s = Settings::default();
        let name = names::runconfigs(&crate::persist::root_hash(ROOT));
        assert_eq!(refresh(&mut io, ROOT, &s, &st, &Meta::new(ROOT)), Ok(true));
        let first = io.data_file(&name).unwrap().to_string();
        assert_eq!(refresh(&mut io, ROOT, &s, &st, &Meta::new(ROOT)), Ok(false), "same content: no write");
        s.extra_flags = vec!["--keep_going".into()];
        assert_eq!(refresh(&mut io, ROOT, &s, &st, &Meta::new(ROOT)), Ok(true));
        assert_ne!(io.data_file(&name).unwrap(), first);
        // Nothing for a project without targets.
        assert_eq!(refresh(&mut io, ROOT, &s, &ProjectState::new(ROOT), &Meta::new(ROOT)), Ok(false));
    }

    /// After a restart the session has neither a project view nor `bazel info`: the refresh still exports the view's
    /// flags and the version-gated flags of the last sync's Bazel release (as the sync's own export did).
    #[test]
    fn refresh_without_session_view_or_info_matches_the_sync_export() {
        let mut io = FakeIo::new();
        io.add_project_file(ROOT, ".bazelproject", "directories:\n  .\nbuild_flags:\n  --copt=-O2\n");
        let st = state();
        assert!(st.view.is_none() && st.info.is_none());
        let mut meta = Meta::new(ROOT);
        meta.bazel_release = Some("8.2.0".into());
        let s = Settings::default();
        assert_eq!(refresh(&mut io, ROOT, &s, &st, &meta), Ok(true));
        let name = names::runconfigs(&crate::persist::root_hash(ROOT));
        let specs = configs_of(io.data_file(&name).unwrap());
        let test = specs.iter().find(|c| c.name == "test //t:unit_test").unwrap();
        assert!(test.args.contains(&"--copt=-O2".to_string()), "{:?}", test.args);
        assert!(test.args.iter().any(|a| a.starts_with("--remote_download_regex=")), "{:?}", test.args);
    }

    #[test]
    fn fingerprint_tracks_export_settings_only() {
        let a = Settings::default();
        let mut b = a.clone();
        b.auto_sync = "partial".into();
        assert_eq!(settings_fingerprint(&a), settings_fingerprint(&b));
        b.test_output = "errors".into();
        assert_ne!(settings_fingerprint(&a), settings_fingerprint(&b));
        let mut c = a.clone();
        c.max_run_configs = 5;
        assert_ne!(settings_fingerprint(&a), settings_fingerprint(&c));
    }

    #[test]
    fn engine_refresh_emits_once() {
        let mut io = FakeIo::new();
        let mut e = Engine::new();
        let s = Settings::default();
        // Unknown root: nothing.
        assert!(e.refresh_run_configs(&mut io, ROOT, &s).effects.is_empty());
        e.preload(&mut io, ROOT, 100);
        // Known root without targets: nothing.
        assert!(e.refresh_run_configs(&mut io, ROOT, &s).effects.is_empty());
    }
}
