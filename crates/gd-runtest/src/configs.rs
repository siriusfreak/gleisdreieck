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

/// Whether v2.1's sync query would keep a target with `tags` (`gd_bazel_cli::builders::quick_sync_expression`:
/// `attr("tags", "^((?!manual|no-ide).)*$", …)`, only `no-ide` with `allow_manual_targets_sync`). Bazel matches the
/// Java regex against the formatted list `[a, b]`, so a tag that merely *contains* `manual` / `no-ide` (e.g.
/// `manual-only`) excludes the target, and so does any tag holding a Java line terminator (`.` does not match it).
///
/// The v2.1 index never holds an excluded target, so its run configurations never list one; the daemon indexes
/// everything and must apply this to its project-scope tier (docs/DESIGN-v3-daemon.md §5.10, "scope first").
pub fn v21_scope_tags_allowed(tags: &[String], allow_manual: bool) -> bool {
    const LINE_TERMINATORS: [char; 5] = ['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'];
    !tags.iter().any(|t| {
        t.contains("no-ide") || (!allow_manual && t.contains("manual")) || t.contains(LINE_TERMINATORS.as_slice())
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
/// Since v3 a wrapper of [`export_from`] over `index.targets` with `limit = prefs.max` (same result).
pub fn export(index: &gd_index::TargetIndex, common: &gd_bazel_cli::Common, prefs: &Prefs) -> Vec<ConfigSpec> {
    export_from(index.targets.iter(), common, prefs, prefs.max)
}

/// [`export`] over a stream of summaries with a bounded top-k (docs/DESIGN-v3-daemon.md §5.10, S-16): the result
/// equals the first `3 + min(limit, prefs.max)` entries of [`export`] over the same targets in the same order, while
/// holding only that many configurations (the daemon feeds `Snapshot::iter_runnable`; 300 k runnable targets at 1 M).
///
/// `targets` may yield owned summaries or references; non-runnable and external ones are ignored. The iteration
/// order only matters for ties (the same label twice) and for which target answers a recent entry first, exactly as
/// in [`export`].
pub fn export_from<I>(targets: I, common: &gd_bazel_cli::Common, prefs: &Prefs, limit: usize) -> Vec<ConfigSpec>
where
    I: IntoIterator,
    I::Item: std::borrow::Borrow<gd_index::TargetSummary>,
{
    export_from_tiered(targets, common, prefs, limit, &|_| 0)
}

/// [`export_from`] with a tier per target, ranked after the recent entries and before the test/binary split: lower
/// tiers first (the daemon passes 0 for targets in the root's project scope and 1 otherwise, "scope first", §5.10).
/// A constant tier gives [`export_from`].
pub fn export_from_tiered<I>(
    targets: I,
    common: &gd_bazel_cli::Common,
    prefs: &Prefs,
    limit: usize,
    tier: &dyn Fn(&gd_index::TargetSummary) -> u32,
) -> Vec<ConfigSpec>
where
    I: IntoIterator,
    I::Item: std::borrow::Borrow<gd_index::TargetSummary>,
{
    use std::borrow::Borrow;
    use std::collections::{BTreeMap, HashMap};

    let mut out: Vec<ConfigSpec> = adhoc().into_iter().filter(is_valid).collect();
    let k = prefs.max.min(limit).min(MAX_ENTRIES.saturating_sub(out.len()));
    if k == 0 {
        return out;
    }
    // Recent entries by key → lowest position; the first target matching a key takes it (`find` in `export`).
    let mut recent_ids: HashMap<&str, u64> = HashMap::new();
    let mut recent_labels: HashMap<String, u64> = HashMap::new();
    for (i, r) in prefs.recent.iter().enumerate() {
        if ids::kind_of(r).is_some() {
            recent_ids.entry(r.as_str()).or_insert(i as u64);
        } else {
            recent_labels.entry(gd_index::display_label(r)).or_insert(i as u64);
        }
    }

    let mut best: BTreeMap<RankKey, ConfigSpec> = BTreeMap::new();
    let mut by_id: HashMap<String, RankKey> = HashMap::new();
    let mut seq = 0u64;
    for item in targets {
        let t: &gd_index::TargetSummary = item.borrow();
        if t.external || !t.is_runnable() {
            continue;
        }
        seq += 1;
        let kind = if t.is_test { ids::ConfigKind::Test } else { ids::ConfigKind::Run };
        let mut recent: Option<u64> = None;
        if !recent_ids.is_empty() {
            let id = ids::config_id(kind, &t.label);
            if let Some(i) = recent_ids.remove(id.as_str()) {
                recent = Some(i);
            }
        }
        if let Some(i) = recent_labels.remove(t.label.as_str()) {
            recent = Some(recent.map_or(i, |r| r.min(i)));
        }
        let (class, pos, tier) = match recent {
            Some(i) => (0u8, i, 0u32),
            None => (if t.is_test { 1 } else { 2 }, 0, tier(t)),
        };
        if best.len() >= k
            && let Some((max, _)) = best.last_key_value()
            && max.cmp_parts(class != 0, pos, tier, class, &t.label, seq) != std::cmp::Ordering::Greater
        {
            continue;
        }
        let Some(c) = for_target(t, common, prefs) else { continue };
        if !is_valid(&c) {
            continue;
        }
        let key = RankKey { not_recent: class != 0, pos, tier, class, label: t.label.clone(), seq };
        if let Some(old) = by_id.get(&c.id) {
            if *old < key {
                continue;
            }
            best.remove(old);
        }
        by_id.insert(c.id.clone(), key.clone());
        best.insert(key, c);
        if best.len() > k
            && let Some((_, evicted)) = best.pop_last()
        {
            by_id.remove(&evicted.id);
        }
    }
    out.extend(best.into_values());
    out
}

/// Sort key of a per-target entry: recent entries first (by recent position), then by tier, tests before binaries,
/// label, and iteration order (the stable sort in v2.1 `export`). Field order = comparison order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RankKey {
    /// `false` for a recent entry (sorts first).
    not_recent: bool,
    /// Position in `prefs.recent` (recent entries), else 0.
    pos: u64,
    /// Caller's tier (non-recent entries), else 0.
    tier: u32,
    /// 0 recent, 1 test, 2 binary.
    class: u8,
    label: String,
    seq: u64,
}

impl RankKey {
    /// `self` compared with the key the parts would form, without allocating the label.
    fn cmp_parts(&self, not_recent: bool, pos: u64, tier: u32, class: u8, label: &str, seq: u64) -> std::cmp::Ordering {
        self.not_recent
            .cmp(&not_recent)
            .then(self.pos.cmp(&pos))
            .then(self.tier.cmp(&tier))
            .then(self.class.cmp(&class))
            .then_with(|| self.label.as_str().cmp(label))
            .then(self.seq.cmp(&seq))
    }
}
