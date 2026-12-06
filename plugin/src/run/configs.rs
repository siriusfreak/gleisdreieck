//! `ExecutionConfigurations` export: reads `runconfigs-<h>.json` from plugin-dir or memory, never queries bazel
//! (docs/DESIGN.md §4.4.1; 13b).
//!
//! Called with no window, a 2 s budget and only in trusted projects (verify-run-test-ui §1.4). Every entry is checked
//! with `gd_runtest::configs::is_valid` and dropped when invalid: one invalid entry would make the host discard the
//! whole list (C6). The ids returned are remembered per root ([`Exported`]) so launches use a per-target id only when
//! the IDE actually knows it (§4.4.3).

use std::collections::BTreeMap;

use crate::state::Gleisdreieck;
use gd_runtest::configs::{self, ConfigSpec};
use openidea_plugin::{OutputMode, PluginExecutionConfiguration, PluginLaunchConfiguration, PluginRunConfiguration};

/// Ids last returned by the export, per root, with their argv (for `extra_args` and `select_tests`).
#[derive(Debug, Clone, Default)]
pub struct Exported {
    roots: BTreeMap<String, ExportedRoot>,
}

/// One root's last export.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportedRoot {
    /// Program the entries were exported with.
    pub program: String,
    /// Config id → argv (after the program).
    pub args: BTreeMap<String, Vec<String>>,
}

impl Exported {
    /// The last export of `root`.
    pub fn get(&self, root: &str) -> Option<&ExportedRoot> {
        self.roots.get(root)
    }

    /// Whether `id` was in the last list returned for `root`.
    pub fn has(&self, root: &str, id: &str) -> bool {
        self.roots.get(root).is_some_and(|r| r.args.contains_key(id))
    }

    /// The argv of an exported config (any root when `root` is `None`), with its root.
    pub fn args_of(&self, root: Option<&str>, id: &str) -> Option<(&str, &[String])> {
        self.roots
            .iter()
            .filter(|(r, _)| root.is_none_or(|x| x == r.as_str()))
            .find_map(|(r, e)| e.args.get(id).map(|a| (r.as_str(), a.as_slice())))
    }

    /// The roots whose last export lists `id`.
    pub fn roots_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.roots.iter().filter(move |(_, e)| e.args.contains_key(id)).map(|(r, _)| r.as_str())
    }

    /// Records a list returned to the host.
    pub fn record(&mut self, root: &str, program: &str, specs: &[ConfigSpec]) {
        let args = specs.iter().map(|s| (s.id.clone(), s.args.clone())).collect();
        self.roots.insert(root.to_string(), ExportedRoot { program: program.to_string(), args });
    }

    /// Forgets a root (project closed).
    pub fn forget(&mut self, root: &str) {
        self.roots.remove(root);
    }
}

/// The export (§4.4.1).
pub fn execution_configurations(p: &mut Gleisdreieck, project_root: &str) -> Vec<PluginExecutionConfiguration> {
    let root = super::norm_root(project_root);
    let Some(program) = super::program(p, &super::settings(p, &root)) else {
        p.exported.forget(&root);
        return Vec::new();
    };
    let specs = specs_for(p, &root);
    let valid: Vec<ConfigSpec> = specs.into_iter().filter(configs::is_valid).take(configs::MAX_ENTRIES).collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut valid: Vec<ConfigSpec> = valid.into_iter().filter(|s| seen.insert(s.id.clone())).collect();
    let h = gd_engine::persist::root_hash(&root);
    for s in &mut valid {
        root_bep_file(&h, &s.id, &mut s.args);
    }
    p.exported.record(&root, program, &valid);
    valid.iter().map(|s| to_sdk(s, program)).collect()
}

/// Gives a per-target config's BEP file a per-root name: `<dir>/bep-run-<hex16 of id>.json` →
/// `<dir>/bep-run-<h>-<hex16 of id>.json`. Config ids hash only the label and the plugin data dir is shared by every
/// window, so two projects (worktrees of one repository) exporting the same label would otherwise write one BEP file
/// and read each other's results (§4.4.1: concurrent runs never share one). Other names (ad-hoc, already per-root)
/// are kept.
pub fn root_bep_file(h: &str, id: &str, args: &mut [String]) {
    const FLAG: &str = "--build_event_json_file=";
    let plain = gd_runtest::ids::bep_file_for(id);
    let Some(tail) = plain.strip_prefix("bep-run-") else { return };
    for a in args.iter_mut().take_while(|a| a.as_str() != "--") {
        if let Some(path) = a.strip_prefix(FLAG)
            && let Some(dir) = path.strip_suffix(plain.as_str()).filter(|d| d.is_empty() || d.ends_with('/'))
        {
            *a = format!("{FLAG}{dir}bep-run-{h}-{tail}");
        }
    }
}

/// The specs of `root`: `runconfigs-<h>.json` (written by the engine at every sync and on settings/MRU changes),
/// else computed from the in-memory index, else the three ad-hoc entries.
pub fn specs_for(p: &Gleisdreieck, root: &str) -> Vec<ConfigSpec> {
    let h = gd_engine::persist::root_hash(root);
    if let Some(dir) = super::data_dir() {
        let path = gd_engine::persist::data_path(&dir, &gd_engine::persist::names::runconfigs(&h));
        if let Ok(text) = openidea_plugin::host::fs::read_file(&path)
            && let Ok(specs) = serde_json::from_str::<Vec<ConfigSpec>>(&text)
            && !specs.is_empty()
        {
            return specs;
        }
    }
    match super::index(p, root) {
        Some(index) if !index.targets.is_empty() => {
            let s = super::settings(p, root);
            let prefs = configs::Prefs {
                max: s.max_run_configs,
                recent: super::launch::recent(root),
                bep_dir: super::data_dir().unwrap_or_default(),
                test_output: gd_runtest::argv::TestOutput::parse(&s.test_output).unwrap_or_default(),
                version: super::bazel_version(p, root),
            };
            configs::export(index, &super::common(p, root, true), &prefs)
        }
        _ => configs::adhoc(),
    }
}

/// SDK form of one entry: program = the chosen Bazel program, `cwd = None` (project root), no env, `Pipes`.
pub fn to_sdk(s: &ConfigSpec, program: &str) -> PluginExecutionConfiguration {
    PluginExecutionConfiguration {
        launch: PluginLaunchConfiguration {
            config: PluginRunConfiguration {
                id: s.id.clone(),
                name: s.name.clone(),
                program: program.to_string(),
                args: s.args.clone(),
                cwd: None,
                test: s.test,
                framework: s.plugin_tests.then(|| "plugin".to_string()),
            },
            env: Vec::new(),
            debugger: None,
        },
        output_mode: OutputMode::Pipes,
    }
}

#[cfg(test)]
mod tests;
