//! The exported run-configuration list (DESIGN.md §4.4.1, `execution_configurations`). Every entry is validated
//! individually against the host rules (verify-run-test-ui §1.4, C6) and dropped when invalid, because one invalid
//! entry makes the host discard the whole list.

use super::argv::{self, Mode, Request};
use super::{filter, ids};

/// One exported configuration (program, cwd, env and output mode are fixed by the plugin: chosen Bazel program,
/// project root, none, `Pipes`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ConfigSpec {
    /// Short id (`bz-…`, [`ids`]).
    pub id: String,
    /// Display name (`test //pkg:name`).
    pub name: String,
    /// Bazel argv (after the program).
    pub args: Vec<String>,
    /// A test configuration.
    pub test: bool,
    /// `framework = "plugin"` (test tree through `test_results.parse`).
    pub plugin_tests: bool,
}

/// Inputs of [`export`] besides the index.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Prefs {
    /// `maxRunConfigurations`: per-target entries (ad-hoc entries are not counted).
    pub max: usize,
    /// Most recently used first: labels (any form) or per-target config ids.
    pub recent: Vec<String>,
    /// Absolute plugin data directory holding the per-config BEP files.
    pub bep_dir: String,
    /// Setting `testOutput`.
    pub test_output: argv::TestOutput,
    /// Bazel release; `≥ 7` adds `--remote_download_regex` for test outputs (§4.4.1). Interface change WP10-2.
    pub version: Option<gd_core::BazelVersion>,
}

/// Host limit: entries per list (verify-run-test-ui §1.4).
pub const MAX_ENTRIES: usize = 1000;
/// Host limit: name length in UTF-16 units.
pub const MAX_NAME_UTF16: usize = 128;
/// Host limit: arguments per entry.
pub const MAX_ARGS: usize = 256;
/// Host limit: bytes per argument.
pub const MAX_ARG_BYTES: usize = 4096;

/// Whether the host accepts `c` (id rule, name 1–128 UTF-16 units without control characters, ≤ 256 args of
/// ≤ 4 096 bytes without NUL).
pub fn is_valid(c: &ConfigSpec) -> bool {
    let name_len = c.name.encode_utf16().count();
    ids::is_valid_id(&c.id)
        && (1..=MAX_NAME_UTF16).contains(&name_len)
        && !c.name.chars().any(char::is_control)
        && c.args.len() <= MAX_ARGS
        && c.args.iter().all(|a| a.len() <= MAX_ARG_BYTES && !a.contains('\0'))
}

/// The per-target configuration of `t` (`None` when it is neither a test nor a binary).
pub fn for_target(t: &gd_index::TargetSummary, common: &gd_bazel_cli::Common, prefs: &Prefs) -> Option<ConfigSpec> {
    let (kind, mode) = if t.is_test {
        (ids::ConfigKind::Test, Mode::Test)
    } else if t.is_executable {
        (ids::ConfigKind::Run, Mode::Run)
    } else {
        return None;
    };
    let id = ids::config_id(kind, &t.label);
    let mut req = Request::new(mode, vec![t.label.clone()]);
    req.bep_json = Some(gd_core::paths::join(&prefs.bep_dir, &ids::bep_file_for(&id)));
    req.test_output = prefs.test_output;
    req.version = prefs.version.clone();
    if mode == Mode::Test {
        let lang = t.langs.first().copied().unwrap_or(gd_index::Lang::Other);
        req.filter.test_env = filter::lang_env(lang);
    }
    let test = mode == Mode::Test;
    Some(ConfigSpec {
        name: format!("{} {}", mode.command(), t.label),
        args: argv::args(&req, common),
        id,
        test,
        plugin_tests: test,
    })
}

/// The three ad-hoc configurations (args are passed at `start_run`).
pub fn adhoc() -> Vec<ConfigSpec> {
    vec![
        ConfigSpec {
            id: ids::ADHOC_TEST.to_string(),
            name: "Bazel test (plugin)".to_string(),
            args: Vec::new(),
            test: true,
            plugin_tests: true,
        },
        ConfigSpec {
            id: ids::ADHOC_RUN.to_string(),
            name: "Bazel run (plugin)".to_string(),
            args: Vec::new(),
            test: false,
            plugin_tests: false,
        },
        ConfigSpec {
            id: ids::ADHOC_BUILD.to_string(),
            name: "Bazel build (plugin)".to_string(),
            args: Vec::new(),
            test: false,
            plugin_tests: false,
        },
    ]
}

/// Each per-target config gets its own BEP file `<bep_dir>/ids::bep_file_for(id)` (static args, no slot
/// sharing); ad-hoc configs first, then recent, then tests/binaries by label; ≤ prefs.max; all ids valid (§4.4.1).
///
/// Only main-repository targets are listed; recent entries that are no longer in the index are skipped.
pub fn export(index: &gd_index::TargetIndex, common: &gd_bazel_cli::Common, prefs: &Prefs) -> Vec<ConfigSpec> {
    let mut out: Vec<ConfigSpec> = adhoc().into_iter().filter(is_valid).collect();
    let max = prefs.max.min(MAX_ENTRIES.saturating_sub(out.len()));
    let mut seen: std::collections::BTreeSet<String> = out.iter().map(|c| c.id.clone()).collect();
    let runnable: Vec<&gd_index::TargetSummary> =
        index.targets.iter().filter(|t| !t.external && t.is_runnable()).collect();
    let mut ordered: Vec<&gd_index::TargetSummary> = Vec::new();
    for r in &prefs.recent {
        let found = if ids::kind_of(r).is_some() {
            runnable.iter().find(|t| {
                let kind = if t.is_test { ids::ConfigKind::Test } else { ids::ConfigKind::Run };
                ids::config_id(kind, &t.label) == *r
            })
        } else {
            let label = gd_index::display_label(r);
            runnable.iter().find(|t| t.label == label)
        };
        if let Some(t) = found {
            ordered.push(t);
        }
    }
    let mut by_label = runnable.clone();
    by_label.sort_by(|a, b| a.label.cmp(&b.label));
    ordered.extend(by_label.iter().filter(|t| t.is_test));
    ordered.extend(by_label.iter().filter(|t| !t.is_test));
    let mut count = 0usize;
    for t in ordered {
        if count >= max {
            break;
        }
        let Some(c) = for_target(t, common, prefs) else { continue };
        if !is_valid(&c) || !seen.insert(c.id.clone()) {
            continue;
        }
        out.push(c);
        count += 1;
    }
    out
}
